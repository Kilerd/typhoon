#!/usr/bin/env python3
"""Verify `typhoon_rt.wasm` invariants against a base build (RFC-0013 §4.9 #3, §4.11 #5).

Parses the WebAssembly binary format using only the Python standard library and
asserts that compared with `--base`, `--head` has:
  1. An identical export table (section 7: name, kind, index).
  2. Byte-identical function bodies (section 10: code section).
  3. Zero byte size growth (`len(head) <= len(base)`).
"""

from __future__ import annotations

import argparse
import hashlib
import sys
from pathlib import Path

WASM_MAGIC = b"\x00asm\x01\x00\x00\x00"
SECTION_EXPORT = 7
SECTION_CODE = 10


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


def inspect_wasm(data: bytes) -> tuple[list[tuple[str, int, int]], list[bytes]]:
    if len(data) < 8 or data[:8] != WASM_MAGIC:
        raise ValueError("not a valid WebAssembly v1 binary module")
    pos = 8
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
        if section_id == SECTION_EXPORT:
            exports = parse_exports(payload)
        elif section_id == SECTION_CODE:
            bodies = parse_code_bodies(payload)
        pos = end
    return exports, bodies


def compare_wasm(base_bytes: bytes, head_bytes: bytes) -> list[str]:
    base_exports, base_bodies = inspect_wasm(base_bytes)
    head_exports, head_bodies = inspect_wasm(head_bytes)
    errors: list[str] = []

    if base_exports != head_exports:
        base_set = set(base_exports)
        head_set = set(head_exports)
        added = sorted(head_set - base_set)
        removed = sorted(base_set - head_set)
        errors.append(
            f"typhoon_rt.wasm export table changed: "
            f"base={len(base_exports)} head={len(head_exports)} "
            f"added={added[:10]} removed={removed[:10]}"
        )

    if len(base_bodies) != len(head_bodies):
        errors.append(
            f"typhoon_rt.wasm function count changed: base={len(base_bodies)} head={len(head_bodies)}"
        )
    else:
        changed = [i for i, (a, b) in enumerate(zip(base_bodies, head_bodies)) if a != b]
        if changed:
            errors.append(
                f"typhoon_rt.wasm function bodies changed at {len(changed)} index(es): {changed[:10]}"
            )

    delta = len(head_bytes) - len(base_bytes)
    if delta > 0:
        errors.append(
            f"typhoon_rt.wasm grew by +{delta} bytes (base={len(base_bytes)}, head={len(head_bytes)})"
        )
    return errors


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

    # Mutating export name must fail.
    bad_export = base.replace(b"\x01f\x00\x00", b"\x01g\x00\x00")
    assert any("export table changed" in e for e in compare_wasm(base, bad_export))

    # Mutating function body (adding nop 0x01) must fail.
    bad_body = base[:-6] + bytes([10, 5, 1, 3, 0, 0x01, 0x0B])
    errs = compare_wasm(base, bad_body)
    assert any("function bodies changed" in e for e in errs)
    assert any("grew by +1 bytes" in e for e in errs)
    print("check_wasm_rt.py self-test OK")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Verify typhoon_rt.wasm parity against base.")
    parser.add_argument("--base", type=Path, help="Path to base typhoon_rt.wasm")
    parser.add_argument("--head", type=Path, help="Path to head typhoon_rt.wasm")
    parser.add_argument("--self-test", action="store_true", help="Run built-in parser self-tests")
    args = parser.parse_args()

    if args.self_test:
        return self_test()
    if not args.base or not args.head:
        parser.error("--base and --head are required unless --self-test is passed")

    base_bytes = args.base.read_bytes()
    head_bytes = args.head.read_bytes()
    base_sha = hashlib.sha256(base_bytes).hexdigest()
    head_sha = hashlib.sha256(head_bytes).hexdigest()
    base_exports, base_bodies = inspect_wasm(base_bytes)

    print(f"base typhoon_rt.wasm: {len(base_bytes)} bytes  sha256={base_sha}")
    print(f"head typhoon_rt.wasm: {len(head_bytes)} bytes  sha256={head_sha}")
    print(f"exports={len(base_exports)} functions={len(base_bodies)} byte_identical={base_bytes == head_bytes}")

    errors = compare_wasm(base_bytes, head_bytes)
    if errors:
        for err in errors:
            print(f"::error::{err}", file=sys.stderr)
        return 1

    print("typhoon_rt.wasm check OK (+0 B, unchanged export table and function bodies).")
    return 0


if __name__ == "__main__":
    sys.exit(main())
