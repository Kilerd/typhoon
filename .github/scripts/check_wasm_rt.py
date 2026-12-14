#!/usr/bin/env python3
"""Compare `typhoon_rt.wasm` against a base build (RFC-0013 §4.9 #3, §4.11 #5).

Parses the WebAssembly binary format using only the Python standard library and
inspects, compared with `--base`:
  1. The export table (section 7: name, kind, index).
  2. Function bodies (section 10: code section) and imported function count
     (section 2) so changed defined function indices can be labelled with
     exported names when available.
  3. Total byte size delta (`len(head) - len(base)`).

By default, exits non-zero when exports, function bodies, or size regressed.
With `--report-only`, prints a Markdown report (and appends it to
`--summary-file`, e.g. `$GITHUB_STEP_SUMMARY`) and exits 0 regardless of diffs.
"""

from __future__ import annotations

import argparse
import dataclasses
import hashlib
import sys
from pathlib import Path

WASM_MAGIC = b"\x00asm\x01\x00\x00\x00"
SECTION_IMPORT = 2
SECTION_EXPORT = 7
SECTION_CODE = 10


@dataclasses.dataclass
class WasmModuleInfo:
    size: int
    sha256: str
    imported_funcs: int
    exports: list[tuple[str, int, int]]
    bodies: list[bytes]


@dataclasses.dataclass
class WasmDiff:
    base: WasmModuleInfo
    head: WasmModuleInfo
    byte_identical: bool
    added_exports: list[tuple[str, int, int]]
    removed_exports: list[tuple[str, int, int]]
    changed_body_indices: list[int]
    changed_body_labels: list[str]
    func_count_changed: bool

    @property
    def size_delta(self) -> int:
        return self.head.size - self.base.size

    @property
    def exports_changed(self) -> bool:
        return self.base.exports != self.head.exports

    @property
    def bodies_changed(self) -> bool:
        return self.func_count_changed or bool(self.changed_body_indices)


def read_uleb128(data: bytes, pos: int) -> tuple[int, int]:
    result = 0
    shift = 0
    while True:
        if pos >= len(data):
            raise ValueError("unexpected EOF while decoding LEB128")
        b = data[pos]
        pos += 1
        result |= (b & 0x7F) << shift
        if (b & 0x80) == 0:
            return result, pos
        shift += 7
        if shift > 35:
            raise ValueError("LEB128 integer overflow")


def skip_limits(data: bytes, pos: int) -> int:
    if pos >= len(data):
        raise ValueError("truncated limits")
    flags = data[pos]
    pos += 1
    _, pos = read_uleb128(data, pos)
    if flags & 0x01:
        _, pos = read_uleb128(data, pos)
    return pos


def parse_imported_func_count(payload: bytes) -> int:
    count, pos = read_uleb128(payload, 0)
    imported_funcs = 0
    for _ in range(count):
        mod_len, pos = read_uleb128(payload, pos)
        pos += mod_len
        name_len, pos = read_uleb128(payload, pos)
        pos += name_len
        if pos >= len(payload):
            raise ValueError("truncated import descriptor")
        kind = payload[pos]
        pos += 1
        if kind == 0x00:  # func
            _, pos = read_uleb128(payload, pos)
            imported_funcs += 1
        elif kind == 0x01:  # table
            pos += 1  # reftype
            pos = skip_limits(payload, pos)
        elif kind == 0x02:  # mem
            pos = skip_limits(payload, pos)
        elif kind == 0x03:  # global
            pos += 2  # valtype + mut
        else:
            raise ValueError(f"unknown import kind {kind}")
    if pos != len(payload):
        raise ValueError("trailing bytes in import section")
    return imported_funcs


def parse_exports(payload: bytes) -> list[tuple[str, int, int]]:
    count, pos = read_uleb128(payload, 0)
    exports: list[tuple[str, int, int]] = []
    for _ in range(count):
        name_len, pos = read_uleb128(payload, pos)
        name = payload[pos : pos + name_len].decode("utf-8")
        pos += name_len
        if pos >= len(payload):
            raise ValueError("truncated export entry")
        kind = payload[pos]
        pos += 1
        index, pos = read_uleb128(payload, pos)
        exports.append((name, kind, index))
    if pos != len(payload):
        raise ValueError("trailing bytes in export section")
    return exports


def parse_code_bodies(payload: bytes) -> list[bytes]:
    count, pos = read_uleb128(payload, 0)
    bodies: list[bytes] = []
    for _ in range(count):
        body_len, pos = read_uleb128(payload, pos)
        end = pos + body_len
        if end > len(payload):
            raise ValueError("truncated function body in code section")
        bodies.append(payload[pos:end])
        pos = end
    if pos != len(payload):
        raise ValueError("trailing bytes in code section")
    return bodies


def inspect_wasm(data: bytes) -> WasmModuleInfo:
    if len(data) < 8 or data[:8] != WASM_MAGIC:
        raise ValueError("not a valid WebAssembly v1 binary module")
    pos = 8
    imported_funcs = 0
    exports: list[tuple[str, int, int]] = []
    bodies: list[bytes] = []
    while pos < len(data):
        section_id = data[pos]
        pos += 1
        sec_len, pos = read_uleb128(data, pos)
        end = pos + sec_len
        if end > len(data):
            raise ValueError(f"truncated wasm section {section_id}")
        payload = data[pos:end]
        if section_id == SECTION_IMPORT:
            imported_funcs = parse_imported_func_count(payload)
        elif section_id == SECTION_EXPORT:
            exports = parse_exports(payload)
        elif section_id == SECTION_CODE:
            bodies = parse_code_bodies(payload)
        pos = end
    return WasmModuleInfo(
        size=len(data),
        sha256=hashlib.sha256(data).hexdigest(),
        imported_funcs=imported_funcs,
        exports=exports,
        bodies=bodies,
    )


def diff_wasm(base_bytes: bytes, head_bytes: bytes) -> WasmDiff:
    base = inspect_wasm(base_bytes)
    head = inspect_wasm(head_bytes)
    base_set = set(base.exports)
    head_set = set(head.exports)
    added_exports = sorted(head_set - base_set)
    removed_exports = sorted(base_set - head_set)

    export_names_by_func: dict[int, list[str]] = {}
    for name, kind, idx in head.exports:
        if kind == 0:
            export_names_by_func.setdefault(idx, []).append(name)

    func_count_changed = len(base.bodies) != len(head.bodies)
    changed_indices: list[int] = []
    changed_labels: list[str] = []
    if not func_count_changed:
        for i, (a, b) in enumerate(zip(base.bodies, head.bodies)):
            if a != b:
                changed_indices.append(i)
                func_idx = head.imported_funcs + i
                names = export_names_by_func.get(func_idx)
                if names:
                    changed_labels.append(f"body[{i}] (func {func_idx}: {', '.join(names)})")
                else:
                    changed_labels.append(f"body[{i}] (func {func_idx})")

    return WasmDiff(
        base=base,
        head=head,
        byte_identical=(base_bytes == head_bytes),
        added_exports=added_exports,
        removed_exports=removed_exports,
        changed_body_indices=changed_indices,
        changed_body_labels=changed_labels,
        func_count_changed=func_count_changed,
    )


def compare_wasm(base_bytes: bytes, head_bytes: bytes) -> list[str]:
    d = diff_wasm(base_bytes, head_bytes)
    errors: list[str] = []
    if d.exports_changed:
        errors.append(
            f"typhoon_rt.wasm export table changed: "
            f"base={len(d.base.exports)} head={len(d.head.exports)} "
            f"added={d.added_exports[:10]} removed={d.removed_exports[:10]}"
        )
    if d.func_count_changed:
        errors.append(
            f"typhoon_rt.wasm function count changed: "
            f"base={len(d.base.bodies)} head={len(d.head.bodies)}"
        )
    elif d.changed_body_indices:
        errors.append(
            f"typhoon_rt.wasm function bodies changed at {len(d.changed_body_indices)} "
            f"index(es): {d.changed_body_labels[:10]}"
        )
    if d.size_delta > 0:
        errors.append(
            f"typhoon_rt.wasm grew by +{d.size_delta} bytes "
            f"(base={d.base.size}, head={d.head.size})"
        )
    return errors


def format_markdown_report(d: WasmDiff) -> str:
    sign = "+" if d.size_delta >= 0 else ""
    export_status = (
        f"unchanged ({len(d.head.exports)} exports)"
        if not d.exports_changed
        else f"changed (base={len(d.base.exports)}, head={len(d.head.exports)})"
    )
    if d.func_count_changed:
        body_status = f"count changed (base={len(d.base.bodies)}, head={len(d.head.bodies)})"
    elif d.changed_body_indices:
        body_status = f"{len(d.changed_body_indices)}/{len(d.head.bodies)} changed"
    else:
        body_status = f"unchanged ({len(d.head.bodies)} functions)"

    lines = [
        "### `typhoon_rt.wasm` Diff Report (informational)",
        "",
        "| Metric | Base | Head | Delta / Status |",
        "|---|---:|---:|---|",
        f"| Size (bytes) | `{d.base.size}` | `{d.head.size}` | `{sign}{d.size_delta} B` |",
        f"| SHA-256 | `{d.base.sha256[:16]}…` | `{d.head.sha256[:16]}…` | `byte_identical={d.byte_identical}` |",
        f"| Exports | `{len(d.base.exports)}` | `{len(d.head.exports)}` | {export_status} |",
        f"| Function bodies | `{len(d.base.bodies)}` | `{len(d.head.bodies)}` | {body_status} |",
    ]
    if d.added_exports:
        lines.append("")
        lines.append(f"- **Added exports** ({len(d.added_exports)}): `{d.added_exports[:20]}`")
    if d.removed_exports:
        lines.append("")
        lines.append(f"- **Removed exports** ({len(d.removed_exports)}): `{d.removed_exports[:20]}`")
    if d.changed_body_labels:
        shown = ", ".join(f"`{lbl}`" for lbl in d.changed_body_labels[:20])
        suffix = f" (+{len(d.changed_body_labels) - 20} more)" if len(d.changed_body_labels) > 20 else ""
        lines.append("")
        lines.append(f"- **Changed functions** ({len(d.changed_body_labels)}): {shown}{suffix}")
    lines.append("")
    return "\n".join(lines)


def self_test() -> int:
    # Minimal valid module: 1 export "f" (func 0), 1 empty function body.
    base = (
        WASM_MAGIC
        + bytes([1, 4, 1, 0x60, 0, 0])  # type section: () -> ()
        + bytes([3, 2, 1, 0])  # func section: func 0 has type 0
        + bytes([7, 5, 1, 1, ord("f"), 0, 0])  # export section: "f" -> func 0
        + bytes([10, 4, 1, 2, 0, 0x0B])  # code section: 0 locals, end
    )
    assert compare_wasm(base, base) == []
    report_same = format_markdown_report(diff_wasm(base, base))
    assert "unchanged (1 exports)" in report_same
    assert "unchanged (1 functions)" in report_same

    # Mutating export name must be detected.
    bad_export = base.replace(b"\x01f\x00\x00", b"\x01g\x00\x00")
    assert any("export table changed" in e for e in compare_wasm(base, bad_export))
    report_export = format_markdown_report(diff_wasm(base, bad_export))
    assert "Added exports" in report_export and "Removed exports" in report_export

    # Mutating function body (adding nop 0x01) must be detected and labelled.
    bad_body = base[:-6] + bytes([10, 5, 1, 3, 0, 0x01, 0x0B])
    errs = compare_wasm(base, bad_body)
    assert any("function bodies changed" in e for e in errs)
    assert any("grew by +1 bytes" in e for e in errs)
    report_body = format_markdown_report(diff_wasm(base, bad_body))
    assert "body[0] (func 0: f)" in report_body
    print("check_wasm_rt.py self-test OK")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Compare typhoon_rt.wasm against a base build.")
    parser.add_argument("--base", type=Path, help="Path to base typhoon_rt.wasm")
    parser.add_argument("--head", type=Path, help="Path to head typhoon_rt.wasm")
    parser.add_argument("--self-test", action="store_true", help="Run built-in parser self-tests")
    parser.add_argument(
        "--report-only",
        action="store_true",
        help="Report differences and always exit 0 instead of failing on diffs",
    )
    parser.add_argument(
        "--summary-file",
        type=Path,
        help="Append the Markdown diff report to this file (e.g. $GITHUB_STEP_SUMMARY)",
    )
    args = parser.parse_args()

    if args.self_test:
        return self_test()
    if not args.base or not args.head:
        parser.error("--base and --head are required unless --self-test is passed")

    base_bytes = args.base.read_bytes()
    head_bytes = args.head.read_bytes()
    d = diff_wasm(base_bytes, head_bytes)
    report = format_markdown_report(d)

    print(f"base typhoon_rt.wasm: {d.base.size} bytes  sha256={d.base.sha256}")
    print(f"head typhoon_rt.wasm: {d.head.size} bytes  sha256={d.head.sha256}")
    print(
        f"exports={len(d.head.exports)} functions={len(d.head.bodies)} "
        f"byte_identical={d.byte_identical}"
    )
    print()
    print(report)

    if args.summary_file:
        with args.summary_file.open("a", encoding="utf-8") as fh:
            fh.write(report)

    if args.report_only:
        return 0

    errors = compare_wasm(base_bytes, head_bytes)
    if errors:
        for err in errors:
            print(f"::error::{err}", file=sys.stderr)
        return 1

    print("typhoon_rt.wasm check OK (+0 B, unchanged export table and function bodies).")
    return 0


if __name__ == "__main__":
    sys.exit(main())
