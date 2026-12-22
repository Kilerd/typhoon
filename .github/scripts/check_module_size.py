#!/usr/bin/env python3
"""Ratcheted Rust module size check (stdlib only).

    python3 .github/scripts/check_module_size.py --base-ref origin/master [--pr N]  # like the pr workflow
    python3 .github/scripts/check_module_size.py --generate-exceptions   # the size of every file over a limit
    python3 .github/scripts/check_module_size.py --self-test             # verify .rs and compiler/**/*.ty rules

Limits per .rs file, in physical lines (blank lines and comments count):
  - prod LOC (lines outside top-level `#[cfg(test)]` items): soft 1,000
    (a warning), hard 1,500
  - total LOC: hard 3,000
Files named `tests.rs` or `*_tests.rs` and files under a `tests/` directory are
all test code (prod 0); the total limit still applies to them.

Limits per `compiler/**/*.ty` file (when `compiler/` exists), in physical lines:
  - soft 1,000 (a warning), hard 1,500
  - generated files are exempt: `compiler/stdsrc/generated*.ty` or any `.ty`
    file whose first line contains `# @generated`

Files over a hard limit are listed in `ci/module_size_exceptions.txt`, one per
line, with their exact size (`#` starts a comment):
    <relative/path.rs> <prod_loc> <total_loc>
The ratchet is strict:
  1. A file not in the list fails when it exceeds a hard limit.
  2. A listed file fails when it grows past its line, and when it shrinks
     without its line being lowered to match; it fails once it is back within
     the hard limits (delete its line), and when it no longer exists.
  3. With --base-ref, the list itself fails when a line is added or raised
     compared with the list on that ref (a ref without the list counts as an
     empty list).
  4. A line ending in `# headroom: #<PR> [#<PR> ...]` is a one-off allowance
     for PRs that were open when the ratchet came in: the file may be below
     its line (a warning). Only the PRs it names (--pr) may grow the file up
     to its line; for any other PR, or without --pr, the file may not grow
     past its size on --base-ref. Every run lists these lines as a warning.
     Against the base, a new headroom line or a new PR number in one fails.
  5. A path listed twice fails.

A top-level item under `#[cfg(test)]`, or under `#[cfg(all(...))]` with `test`
among its arguments (`#[cfg(all(test, unix))]`), is test code: it runs from the
attribute to its `;` or to the `}` that closes its body, and the same predicate
in `#![cfg(...)]` makes the whole file test code. Comments and string and char
literals are skipped, so braces inside them do not count. Such an attribute
inside an `impl`, a function or a struct counts as prod.
"""

from __future__ import annotations

import argparse
import bisect
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path, PurePosixPath
from typing import NamedTuple

SOFT_PROD_LOC = 1000
HARD_PROD_LOC = 1500
HARD_TOTAL_LOC = 3000

REPO_ROOT = Path(__file__).resolve().parents[2]
SKIP_DIRS = {".git", "vendor", "third_party", "node_modules"}
# Cargo's build output; a `target` directory deeper in the tree is source.
ROOT_SKIP_DIRS = {"target"}

# Where a comment, a string or char literal, or a lifetime starts.
LITERAL_START_RE = re.compile(r"""/[/*]|["']""")
BLOCK_COMMENT_RE = re.compile(r"/\*|\*/")
STRING_TAIL_RE = re.compile(r'(?:\\.|[^"\\])*"', re.S)
CHAR_RE = re.compile(r"'(?:[^'\\\n]|\\(?:u\{[0-9a-fA-F_]{1,6}\}|x[0-9a-fA-F]{2}|.))'")
NOT_NEWLINE_RE = re.compile(r"[^\n]")
# On blanked code: a bracket, or the start of `#[cfg(...)]` / `#![cfg(...)]`.
SCAN_RE = re.compile(r"[()\[\]{}]|#\s*(!?)\s*\[\s*cfg\s*\(")
PAREN_RE = re.compile(r"[()]")
ATTR_CLOSE_RE = re.compile(r"\s*\]")
CFG_ALL_RE = re.compile(r"\s*all\s*\((.*)\)\s*", re.S)
ITEM_RE = re.compile(r"[()\[\]{};]")
TRAILING_SEMI_RE = re.compile(r"\s*;")
# The comment of an exceptions line, after its `#`.
HEADROOM_RE = re.compile(r"\s*headroom\b")
HEADROOM_PRS_RE = re.compile(r"\s*headroom:\s*(#\d+(?:\s+#\d+)*)\s*$")


def raw_string_hashes(src: str, quote: int) -> int | None:
    """The number of `#` of the raw string (`r"`, `r#"`, `br#"`, `cr#"`) whose
    opening quote is at `quote`, or None when it is not a raw string."""
    k = quote
    while k > 0 and src[k - 1] == "#":
        k -= 1
    hashes = quote - k
    if k == 0 or src[k - 1] != "r":
        return None
    k -= 1
    if k > 0 and src[k - 1] in "bc":
        k -= 1
    if k > 0 and (src[k - 1].isalnum() or src[k - 1] == "_"):
        return None
    return hashes


def blank_comments_and_literals(src: str) -> str:
    """Return `src` with comments and string and char literals replaced by
    spaces; newlines stay, so offsets and line numbers do not move."""
    out: list[str] = []
    pos = 0
    n = len(src)
    while True:
        m = LITERAL_START_RE.search(src, pos)
        if m is None:
            out.append(src[pos:])
            return "".join(out)
        start = m.start()
        tok = m.group()
        if tok == "//":
            end = src.find("\n", start)
            end = n if end < 0 else end
        elif tok == "/*":  # block comments nest
            depth = 0
            end = n
            for c in BLOCK_COMMENT_RE.finditer(src, start):
                depth += 1 if c.group() == "/*" else -1
                if depth == 0:
                    end = c.end()
                    break
        elif tok == '"':
            hashes = raw_string_hashes(src, start)
            if hashes is None:
                tail = STRING_TAIL_RE.match(src, start + 1)
                end = tail.end() if tail else n
            else:
                close = src.find('"' + "#" * hashes, start + 1)
                end = n if close < 0 else close + 1 + hashes
        else:
            char = CHAR_RE.match(src, start)
            if char is None:  # a lifetime or a loop label
                out.append(src[pos : start + 1])
                pos = start + 1
                continue
            end = char.end()
        out.append(src[pos:start])
        out.append(NOT_NEWLINE_RE.sub(" ", src[start:end]))
        pos = end


def item_end(code: str, pos: int) -> int:
    """Offset of the last character of the item that starts at `pos`: its `;`,
    or the `}` that closes its body (or a `;` right after that `}`)."""
    depth = 0
    for m in ITEM_RE.finditer(code, pos):
        c = m.group()
        if c in "([{":
            depth += 1
        elif c == ";":
            if depth == 0:
                return m.start()
        else:
            depth -= 1
            if depth < 0:
                return m.start() - 1
            if depth == 0 and c == "}":
                semi = TRAILING_SEMI_RE.match(code, m.end())
                return semi.end() - 1 if semi else m.start()
    return len(code) - 1


def cfg_requires_test(pred: str) -> bool:
    """Whether the cfg predicate `pred` holds only under test: `test`, or an
    `all(...)` with such a predicate among its arguments."""
    if pred.strip() == "test":
        return True
    m = CFG_ALL_RE.fullmatch(pred)
    if m is None:
        return False
    args = m.group(1)
    depth = 0
    start = 0
    for i, c in enumerate(args):
        if c == "(":
            depth += 1
        elif c == ")":
            depth -= 1
        elif c == "," and depth == 0:
            if cfg_requires_test(args[start:i]):
                return True
            start = i + 1
    return cfg_requires_test(args[start:])


def test_cfg_end(code: str, pos: int) -> int | None:
    """For the `cfg(` that ends at `pos`, the offset right after the `]` that
    closes its attribute when its predicate holds only under test, else None."""
    depth = 0
    for m in PAREN_RE.finditer(code, pos):
        if m.group() == "(":
            depth += 1
        elif depth > 0:
            depth -= 1
        else:
            close = ATTR_CLOSE_RE.match(code, m.end())
            if close is None or not cfg_requires_test(code[pos : m.start()]):
                return None
            return close.end()
    return None


def is_test_file(rel: str) -> bool:
    parts = rel.split("/")
    name = parts[-1]
    return name == "tests.rs" or name.endswith("_tests.rs") or "tests" in parts[:-1]


def count_prod_and_total_loc(src: str, rel: str) -> tuple[int, int]:
    """Return (prod_loc, total_loc) of the Rust source `src` at path `rel`."""
    total = len(src.splitlines())
    if is_test_file(rel):
        return 0, total
    code = blank_comments_and_literals(src)
    line_starts = [0] + [m.end() for m in re.finditer("\n", code)]
    test_lines: set[int] = set()
    depth = 0
    pos = 0
    while True:
        m = SCAN_RE.search(code, pos)
        if m is None:
            break
        tok = m.group()
        pos = m.end()
        if tok[0] == "#":
            if depth > 0 or (attr_end := test_cfg_end(code, m.end())) is None:
                pos = m.start() + 1  # not test code: count its brackets as usual
                continue
            if m.group(1):  # `#![cfg(test)]` or the like: the whole file is test code
                return 0, total
            end = item_end(code, attr_end)
            first = bisect.bisect_right(line_starts, m.start()) - 1
            last = bisect.bisect_right(line_starts, end) - 1
            test_lines.update(range(first, last + 1))
            pos = end + 1
        elif tok in "([{":
            depth += 1
        else:
            depth = max(0, depth - 1)
    test_loc = sum(1 for i in test_lines if i < total)
    return total - test_loc, total


class Entry(NamedTuple):
    prod: int
    total: int
    headroom: tuple[int, ...]  # the PRs of a `# headroom:` line, else empty


def parse_exceptions(text: str, name: str) -> tuple[dict[str, Entry], list[str]]:
    """The lines of an exceptions file by path, and the errors in it."""
    entries: dict[str, Entry] = {}
    errors: list[str] = []
    for lineno, raw in enumerate(text.splitlines(), 1):
        data, _, comment = raw.partition("#")
        parts = data.split()
        if not parts:
            continue
        if len(parts) != 3 or not (parts[1].isdigit() and parts[2].isdigit()):
            errors.append(f"file={name},line={lineno}::BAD LINE: expected '<path> <prod_loc> <total_loc>'")
            continue
        headroom: tuple[int, ...] = ()
        if HEADROOM_RE.match(comment):
            prs = HEADROOM_PRS_RE.match(comment)
            if prs is None:
                errors.append(
                    f"file={name},line={lineno}::HEADROOM WITHOUT PR {parts[0]}: "
                    "write `# headroom: #<PR> [#<PR> ...]`"
                )
            else:
                headroom = tuple(int(n) for n in re.findall(r"\d+", prs.group(1)))
        if parts[0] in entries:
            errors.append(f"file={name},line={lineno}::BAD LINE: {parts[0]} is listed twice")
            continue
        entries[parts[0]] = Entry(int(parts[1]), int(parts[2]), headroom)
    return entries, errors


def prs(entry: Entry) -> str:
    return " ".join(f"#{n}" for n in entry.headroom)


def is_exempt_compiler_ty(rel: str, src: str) -> bool:
    """Whether a `compiler/**/*.ty` file is a generated source exempt from size limits."""
    path = PurePosixPath(rel)
    if path.parent.as_posix() == "compiler/stdsrc" and path.name.startswith("generated") and path.name.endswith(".ty"):
        return True
    first_line = src.splitlines()[0] if src else ""
    return "# @generated" in first_line


def count_loc(src: str, rel: str) -> tuple[int, int]:
    """Return (prod_loc, total_loc) for a tracked `.rs` or `compiler/**/*.ty` file."""
    if rel.endswith(".ty"):
        total = len(src.splitlines())
        return total, total
    return count_prod_and_total_loc(src, rel)


def iter_rs_files(root: Path) -> list[Path]:
    result: list[Path] = []
    for dirpath, dirnames, filenames in os.walk(root):
        skip = SKIP_DIRS | ROOT_SKIP_DIRS if dirpath == str(root) else SKIP_DIRS
        dirnames[:] = [d for d in dirnames if d not in skip]
        for fname in filenames:
            if fname.endswith(".rs"):
                result.append(Path(dirpath) / fname)
    return sorted(result)


def iter_compiler_ty_files(root: Path) -> list[Path]:
    """Return every `.ty` file under `root/compiler/`, or `[]` when absent."""
    compiler_dir = root / "compiler"
    if not compiler_dir.is_dir():
        return []
    result: list[Path] = []
    for dirpath, dirnames, filenames in os.walk(compiler_dir):
        dirnames[:] = [d for d in dirnames if d not in SKIP_DIRS]
        for fname in filenames:
            if fname.endswith(".ty"):
                result.append(Path(dirpath) / fname)
    return sorted(result)


def measure(root: Path) -> list[tuple[str, int, int]]:
    """(relative path, prod LOC, total LOC) of every checked `.rs` and
    non-exempt `compiler/**/*.ty` file under `root`."""
    sizes: list[tuple[str, int, int]] = []
    for f in iter_rs_files(root):
        rel = f.relative_to(root).as_posix()
        src = f.read_text(encoding="utf-8", errors="replace")
        sizes.append((rel, *count_prod_and_total_loc(src, rel)))
    for f in iter_compiler_ty_files(root):
        rel = f.relative_to(root).as_posix()
        src = f.read_text(encoding="utf-8", errors="replace")
        if is_exempt_compiler_ty(rel, src):
            continue
        sizes.append((rel, *count_loc(src, rel)))
    return sorted(sizes, key=lambda item: item[0])


def headroom_error(root: Path, rel: str, prod: int, total: int, entry: Entry, args: argparse.Namespace) -> str | None:
    """The error when this PR is not one the headroom line of `rel` names and
    the file is bigger than on --base-ref."""
    if args.pr in entry.headroom:
        return None
    if not args.base_ref:
        return f"file={rel}::HEADROOM {rel}: pass --base-ref to check it (the headroom is only for {prs(entry)})."
    src = git_show(root, args.base_ref, rel)
    base_prod, base_total = count_loc(src, rel) if src is not None else (0, 0)
    if prod <= base_prod and total <= base_total:
        return None
    return (
        f"file={rel}::HEADROOM NOT FOR THIS PR {rel}: prod={prod} total={total}, over its size on "
        f"{args.base_ref} ({base_prod} {base_total}). The headroom is only for {prs(entry)}: put the new code "
        "in a new module or split the file first."
    )


def check_sizes(
    root: Path, sizes: list[tuple[str, int, int]], entries: dict[str, Entry], exc: str, args: argparse.Namespace
) -> tuple[list[str], list[str]]:
    """Errors and warnings for the files against the limits and their lines."""
    errors: list[str] = []
    warnings: list[str] = []
    for rel, prod, total in sizes:
        entry = entries.get(rel)
        size = f"prod={prod} total={total}"
        if entry is None:
            if prod > args.hard_prod or total > args.hard_total:
                errors.append(
                    f"file={rel}::OVER LIMIT {rel}: {size} (limits prod {args.hard_prod}, total {args.hard_total}). "
                    "Split the file; new lines in the exceptions list are not accepted."
                )
            elif prod > args.soft_prod:
                warnings.append(f"file={rel}::SOFT WARN {rel}: {size} (soft limit prod {args.soft_prod})")
            continue
        line = f"its line ({entry.prod} {entry.total})"
        if prod > entry.prod or total > entry.total:
            errors.append(
                f"file={rel}::GROWN {rel}: {size}, over {line}. Listed files may not grow: put the new code "
                "in a new module or split the file first. Raising the line is not accepted."
            )
        elif prod <= args.hard_prod and total <= args.hard_total:
            errors.append(f"file={rel}::WITHIN LIMITS {rel}: {size}. Delete its line from {exc}.")
        elif entry.headroom and (error := headroom_error(root, rel, prod, total, entry, args)):
            errors.append(error)
        elif (prod, total) != (entry.prod, entry.total):
            if entry.headroom:
                warnings.append(f"file={rel}::HEADROOM {rel}: {size}, below {line}, kept for {prs(entry)}")
            else:
                errors.append(
                    f"file={rel}::SHRUNK {rel}: {size}, below {line}. "
                    f"Lower its line in {exc} to '{rel} {prod} {total}' in this PR."
                )
    for rel in sorted(set(entries) - {rel for rel, _, _ in sizes}):
        errors.append(f"file={exc}::MISSING FILE {rel}: delete its line from {exc}.")
    return errors, warnings


def check_against_base(entries: dict[str, Entry], base: dict[str, Entry], exc: str, ref: str) -> list[str]:
    """Errors for lines added or raised in the exceptions list compared with `ref`."""
    errors: list[str] = []
    for rel, entry in entries.items():
        old = base.get(rel)
        if old is None:
            errors.append(
                f"file={exc}::ADDED {rel}: no line for it on {ref}. "
                "New lines are not accepted: split the file instead."
            )
            continue
        if entry.prod > old.prod or entry.total > old.total:
            errors.append(
                f"file={exc}::RAISED {rel}: ({old.prod} {old.total}) on {ref}, ({entry.prod} {entry.total}) here. "
                "Lines may only go down: put the new code in a new module or split the file first."
            )
        if set(entry.headroom) - set(old.headroom):
            errors.append(f"file={exc}::HEADROOM ADDED {rel}: headroom is a one-off and cannot be added.")
    return errors


def check_base_ref(root: Path, ref: str):
    """Exit when `ref` is not a commit."""
    verify = ["git", "-C", str(root), "rev-parse", "--verify", "--quiet", f"{ref}^{{commit}}"]
    if subprocess.run(verify, capture_output=True).returncode:
        sys.exit(f"::error::BASE REF {ref} not found (fetch it first)")


def git_show(root: Path, ref: str, rel: str) -> str | None:
    """The file `rel` (relative to `root`) on `ref`, or None when `ref` has none."""
    shown = subprocess.run(
        ["git", "-C", str(root), "show", f"{ref}:./{rel}"], capture_output=True, encoding="utf-8", errors="replace"
    )
    return shown.stdout if shown.returncode == 0 else None


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Check Rust and compiler .ty module sizes with a strict ratchet.")
    parser.add_argument("--root", type=Path, default=Path("."), help="tree to scan (default: current directory)")
    parser.add_argument(
        "--exceptions",
        default="ci/module_size_exceptions.txt",
        help="exceptions file, relative to --root",
    )
    parser.add_argument(
        "--base-ref",
        help="git ref to compare with: its exceptions file may not gain or raise a line, and headroom files may "
        "not grow past their size there (except for --pr)",
    )
    parser.add_argument("--pr", type=int, help="number of the PR being checked; only it may use a headroom line naming it")
    parser.add_argument(
        "--generate-exceptions",
        action="store_true",
        help="print the files over a hard limit in the exceptions format and exit 0",
    )
    parser.add_argument("--self-test", action="store_true", help="run built-in boundary tests for .rs and .ty rules")
    parser.add_argument("--soft-prod", type=int, default=SOFT_PROD_LOC)
    parser.add_argument("--hard-prod", type=int, default=HARD_PROD_LOC)
    parser.add_argument("--hard-total", type=int, default=HARD_TOTAL_LOC)
    return parser


def self_test() -> int:
    """Verify `.ty` soft/hard limits, missing `compiler/`, and generated-file exemptions."""
    args = build_parser().parse_args([])
    with tempfile.TemporaryDirectory(prefix="typhoon-modsize-test-") as tmp:
        root = Path(tmp)
        # Missing compiler/ directory is allowed with 0 errors and 0 warnings.
        (root / "crates" / "demo").mkdir(parents=True)
        (root / "crates" / "demo" / "lib.rs").write_text("fn ok() {}\n" * 10, encoding="utf-8")
        (root / "tests").mkdir()
        (root / "tests" / "big_fixture.ty").write_text("# comment\n" * 2000, encoding="utf-8")
        errs, warns = check_sizes(root, measure(root), {}, args.exceptions, args)
        assert not errs and not warns, f"unexpected issues without compiler/: {errs=} {warns=}"

        # compiler/**/*.ty: <=1000 ok, >1000 soft warn, >1500 hard error, generated exempt.
        (root / "compiler" / "sub").mkdir(parents=True)
        (root / "compiler" / "stdsrc").mkdir(parents=True)
        (root / "compiler" / "ok.ty").write_text("let x = 1;\n" * 1000, encoding="utf-8")
        (root / "compiler" / "sub" / "soft.ty").write_text("let x = 1;\n" * 1001, encoding="utf-8")
        (root / "compiler" / "sub" / "hard.ty").write_text("let x = 1;\n" * 1501, encoding="utf-8")
        (root / "compiler" / "stdsrc" / "generated_http.ty").write_text("let x = 1;\n" * 2000, encoding="utf-8")
        (root / "compiler" / "sub" / "gen_header.ty").write_text(
            "# @generated by tool\n" + "let x = 1;\n" * 2000, encoding="utf-8"
        )
        (root / "compiler" / "sub" / "not_line1.ty").write_text(
            "# regular header\n# @generated\n" + "let x = 1;\n" * 1500, encoding="utf-8"
        )
        errs, warns = check_sizes(root, measure(root), {}, args.exceptions, args)
        assert len(warns) == 1 and "compiler/sub/soft.ty" in warns[0], f"bad warns: {warns}"
        assert len(errs) == 2, f"expected 2 hard errors, got {errs}"
        assert any("compiler/sub/hard.ty" in e for e in errs), f"missing hard.ty: {errs}"
        assert any("compiler/sub/not_line1.ty" in e for e in errs), f"missing not_line1.ty: {errs}"
    print("check_module_size.py self-test OK")
    return 0


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    if args.self_test:
        return self_test()

    root = args.root.resolve()
    sizes = measure(root)
    if args.base_ref and not args.generate_exceptions:
        check_base_ref(root, args.base_ref)

    if args.generate_exceptions:
        print("# <path> <prod_loc> <total_loc>")
        for rel, prod, total in sizes:
            if prod > args.hard_prod or total > args.hard_total:
                print(f"{rel} {prod} {total}")
        return 0

    exc = args.exceptions
    exc_path = root / exc
    text = exc_path.read_text(encoding="utf-8") if exc_path.exists() else ""
    entries, errors = parse_exceptions(text, exc)
    size_errors, warnings = check_sizes(root, sizes, entries, exc, args)
    errors += size_errors

    if args.base_ref:
        # A ref without the list counts as an empty list, so deleting the list
        # does not lift the ratchet.
        base_text = git_show(root, args.base_ref, exc) or ""
        errors += check_against_base(entries, parse_exceptions(base_text, exc)[0], exc, args.base_ref)

    headroom = [f"{rel} ({prs(e)})" for rel, e in sorted(entries.items()) if e.headroom]
    if headroom:
        warnings.append(
            f"file={exc}::HEADROOM lines, a one-off for PRs open when the ratchet came in; "
            f"tighten each once its PRs land or close: {', '.join(headroom)}"
        )

    # GitHub Actions annotations: `::error file=<path>::<message>`.
    for w in warnings:
        print(f"::warning {w}")
    for e in errors:
        print(f"::error {e}")

    if errors:
        print(
            f"\nModule size check FAILED ({len(errors)} error(s), {len(warnings)} warning(s)). "
            f"See the module size ratchet rules at the top of {Path(__file__).resolve().relative_to(REPO_ROOT)} "
            f"and the exceptions in {exc}."
        )
        return 1

    print(f"Module size check OK ({len(sizes)} files checked, {len(warnings)} warning(s)).")
    return 0


if __name__ == "__main__":
    sys.exit(main())
