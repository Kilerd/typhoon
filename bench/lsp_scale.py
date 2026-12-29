#!/usr/bin/env python3
"""Does the work of `typhoon lsp` grow with what it is given, and no faster?

Each case is measured at one size and at twice that size, both within the limits of the
server (more than that is refused, which costs next to nothing). The larger one may take
at most `--limit` times as long, and as much memory on top of what an idle server has:

    frames       messages in a row that need no answer
    escapes      one message, nearly all of it escapes in a string
    elements     one message, nearly all of it elements of one array
    places       places on one long line that become UTF-16 positions

    python3 bench/lsp_scale.py --typhoon target/release/typhoon

`places` measures `compiler/lsp/positions.ty` in a program of its own, as the server never
sends more than 200 diagnostics for one file. Python 3 standard library only.
"""

from __future__ import annotations

import argparse
import pathlib
import statistics
import subprocess
import sys
import tempfile
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent
MIB = 1 << 20

# The largest message that the server reads.
MAX_BODY = 16 * MIB

PLACES = """\
import lsp.positions.LineIndex;
import std.env;
import std.io;
import std.time;

fn main() {
    let args = env.args();
    let count = int.parse(args[1]).expect("a number of places");
    let raw = "é = 1; ".join(["" for _ in range(int.parse(args[0]).expect("a length") // 8 + 1)]).encode();
    let start = time.monotonic_ns();
    let index = LineIndex.new(raw);
    let mut sum = 0;
    for i in range(count) {
        sum += index.position(len(raw) // count * i).character;
    }
    print(f"{time.monotonic_ns() - start} {sum}");
    # The memory is read before the end.
    let _ = io.read_stdin();
}
"""


def frame(body: bytes) -> bytes:
    return b"Content-Length: %d\r\n\r\n%s" % (len(body), body)


def request(number: int, method: str) -> bytes:
    return frame(b'{"jsonrpc":"2.0","id":%d,"method":"%s","params":{}}' % (number, method.encode()))


def notification(params: bytes) -> bytes:
    return b'{"jsonrpc":"2.0","method":"$/scale","params":%s}' % params


def frames(count: int) -> bytes:
    return frame(notification(b"{}")) * count


def escapes(size: int) -> bytes:
    room = size - len(notification(b'[""]'))
    return frame(notification(b'["%s"]' % (b"\\n" * (room // 2) + b"n" * (room % 2))))


def elements(count: int) -> bytes:
    # The message, its three fields and the array are values as well.
    return frame(b"[" + b",".join([b"0"] * count) + b"]")


def peak(pid: int) -> int:
    """The peak memory of the running process `pid`, in bytes, or 0 where there is no way to tell.

    What `wait4` says is no use: that counts the memory of this script as well, which the
    process shares until it runs its program.
    """
    try:
        status = pathlib.Path(f"/proc/{pid}/status").read_text()
    except OSError:
        return 0
    return int(status.split("VmHWM:")[1].split()[0]) * 1024


def answer(stream: object) -> bytes:
    length = int(stream.readline().removeprefix(b"Content-Length: "))
    return stream.read(length + 2)


def serve(typhoon: str, load: bytes) -> tuple[float, int]:
    """How long the server takes for `load`, and its peak memory."""
    server = subprocess.Popen(
        [typhoon, "lsp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL
    )
    server.stdin.write(request(1, "initialize"))
    server.stdin.flush()
    answer(server.stdout)
    start = time.monotonic()
    # An array has an answer, which says that it is no message.
    server.stdin.write(load + request(2, "scale/end"))
    server.stdin.flush()
    while b'"id":2' not in answer(server.stdout):
        pass
    seconds = time.monotonic() - start
    memory = peak(server.pid)
    server.stdin.write(request(3, "shutdown"))
    server.stdin.close()
    server.stdout.read()
    if server.wait() != 0:
        sys.exit(f"error: the server ended with exit code {server.returncode}")
    return seconds, memory


def convert(program: pathlib.Path, size: int, count: int) -> tuple[float, int]:
    child = subprocess.Popen(
        [program, str(size), str(count)], stdin=subprocess.PIPE, stdout=subprocess.PIPE
    )
    nanoseconds = int(child.stdout.readline().split()[0])
    memory = peak(child.pid)
    child.stdin.close()
    if child.wait() != 0:
        sys.exit(f"error: the program for `places` ended with exit code {child.returncode}")
    return nanoseconds / 1e9, memory


def median(measure: object, runs: int) -> tuple[float, int]:
    taken = [measure() for _ in range(runs)]
    return statistics.median(t for t, _ in taken), int(statistics.median(m for _, m in taken))


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--typhoon", default=str(ROOT / "target/release/typhoon"))
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--limit", type=float, default=2.5)
    args = parser.parse_args()
    typhoon = str(pathlib.Path(args.typhoon).resolve())

    with tempfile.TemporaryDirectory() as scratch:
        directory = pathlib.Path(scratch)
        (directory / "lsp").symlink_to(ROOT / "compiler/lsp")
        (directory / "places.ty").write_text(PLACES)
        program = directory / "places"
        build = [typhoon, "build", "-O2", str(directory / "places.ty"), "-o", str(program)]
        subprocess.run(build, check=True)
        cases = [
            ("frames", [(f"{n:,}", lambda n=n: serve(typhoon, frames(n))) for n in (50_000, 100_000)]),
            (
                "escapes",
                [(f"{n // MIB} MiB", lambda n=n: serve(typhoon, escapes(n))) for n in (MAX_BODY // 2, MAX_BODY)],
            ),
            ("elements", [(f"{n:,}", lambda n=n: serve(typhoon, elements(n))) for n in (99_999, 199_998)]),
            (
                "places",
                [
                    (f"{size // 1024} KiB, {n}", lambda size=size, n=n: convert(program, size, n))
                    for size, n in ((MIB // 2, 250), (MIB, 500))
                ],
            ),
        ]
        _, idle = median(lambda: serve(typhoon, b""), args.runs)
        _, idle_program = median(lambda: convert(program, 8, 1), args.runs)
        failed = False
        print("| case | small | large | time | ratio | memory | ratio |\n|---|---|---|---|---|---|---|")
        for name, ((small, run_small), (large, run_large)) in cases:
            base = idle_program if name == "places" else idle
            (time_small, peak_small), (time_large, peak_large) = (
                median(run, args.runs) for run in (run_small, run_large)
            )
            # A few pages more or less say nothing.
            more_small, more_large = (max(m - base, MIB) for m in (peak_small, peak_large))
            time_ratio, memory_ratio = time_large / time_small, more_large / more_small
            failed |= time_ratio > args.limit or memory_ratio > args.limit
            print(
                f"| {name} | {small} | {large} "
                f"| {time_small * 1e3:.1f} -> {time_large * 1e3:.1f} ms | {time_ratio:.2f} "
                f"| {peak_small / MIB:.0f} -> {peak_large / MIB:.0f} MiB | {memory_ratio:.2f} |",
                flush=True,
            )
    if failed:
        sys.exit(f"error: twice the size takes more than {args.limit} times as much")


if __name__ == "__main__":
    main()
