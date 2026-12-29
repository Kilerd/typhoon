#!/usr/bin/env python3
"""Does the work of `typhoon lsp` grow with what it is given, and no faster?

Each case is measured at one size and at twice that size, both within the limits of the
server (more than that is refused, which costs next to nothing). The larger one may take
at most `--limit` times as long, and as much memory on top of what an idle server has:

    frames       messages in a row that need no answer
    escapes      one message, nearly all of it escapes in a string
    elements     one message, nearly all of it elements of one array
    places       places on one long line that become UTF-16 positions
    labels       a function that is declared again and again, for a client that has the
                 place of the first one, behind so many spaces, in the text of each message
    entries      so many programs of one small file, all checked at the start

    python3 bench/lsp_scale.py --typhoon target/release/typhoon

`places` and `labels` measure the modules in `compiler/lsp/` in a program of its own: the
server never sends more than 200 diagnostics for one file, and spends most of its time on
checking. Python 3 standard library only.
"""

from __future__ import annotations

import argparse
import json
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

# So many programs there are for `entries`.
ENTRIES = 800

# A program for `places`: how long the line is, and how many places there are.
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

# A program for `labels`: how many spaces there are, and how many functions after them.
LABELS = """\
import lsp.analysis;
import lsp.documents.Documents;
import lsp.ledger.Ledger;
import lsp.work.Root;
import lsp.work.RootKind;
import std.env;
import std.io;
import std.time;
import stdsrc.mod.StdSources;

fn main() {
    let args = env.args();
    let spaces = int.parse(args[0]).expect("a number of spaces");
    let count = int.parse(args[1]).expect("a number of functions");
    let line = "fn a() {}\\n";
    let text = "".join([" " for _ in range(spaces)]) + "".join([line for _ in range(count + 1)]);
    let docs = Documents.new([]);
    let _ = docs.open("untitled:a", 1, text, False).expect("a document");
    let root = Root.new(RootKind.Text, "untitled:a", "", "?untitled:a");
    let std_sources = StdSources.production();
    let ledger = Ledger.new(False, True);
    let start = time.monotonic_ns();
    let outcome = analysis.check_root(root, docs, std_sources);
    let _ = ledger.record(root.id, outcome.files);
    let sent = ledger.publish(root.own, docs, False);
    print(f"{time.monotonic_ns() - start} {outcome.found} {len(sent)}");
    # The memory is read before the end.
    let _ = io.read_stdin();
}
"""


def frame(body: bytes) -> bytes:
    return b"Content-Length: %d\r\n\r\n%s" % (len(body), body)


def request(number: int, method: str, params: str = "{}") -> bytes:
    text = '{"jsonrpc":"2.0","id":%d,"method":"%s","params":%s}'
    return frame((text % (number, method, params)).encode())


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


def serve(typhoon: str, load: bytes, params: str = "{}", results: int = 0) -> tuple[float, int]:
    """How long the server takes for `load`, and until it has sent the diagnostics of so
    many files, and its peak memory."""
    server = subprocess.Popen(
        [typhoon, "lsp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL
    )
    if results == 0:
        # The start of the process is not what is measured.
        server.stdin.write(request(1, "initialize", params))
        server.stdin.flush()
        answer(server.stdout)
    start = time.monotonic()
    if results > 0:
        server.stdin.write(request(1, "initialize", params))
    # An array has an answer, which says that it is no message.
    server.stdin.write(load + request(2, "scale/end"))
    server.stdin.flush()
    is_read = False
    while not is_read or results > 0:
        body = answer(server.stdout)
        is_read |= b'"id":2' in body
        results -= b"textDocument/publishDiagnostics" in body
    seconds = time.monotonic() - start
    memory = peak(server.pid)
    server.stdin.write(request(3, "shutdown", "null"))
    server.stdin.close()
    server.stdout.read()
    if server.wait() != 0:
        sys.exit(f"error: the server ended with exit code {server.returncode}")
    return seconds, memory


def entries(typhoon: str, directory: pathlib.Path, count: int) -> tuple[float, int]:
    names = [f"p{i}.ty" for i in range(count)]
    params = {"capabilities": {}, "rootUri": directory.as_uri(), "initializationOptions": {"entries": names}}
    return serve(typhoon, b"", json.dumps(params), count)


def compiled(program: pathlib.Path, size: int, count: int) -> tuple[float, int]:
    child = subprocess.Popen(
        [program, str(size), str(count)], stdin=subprocess.PIPE, stdout=subprocess.PIPE
    )
    nanoseconds = int(child.stdout.readline().split()[0])
    memory = peak(child.pid)
    child.stdin.close()
    if child.wait() != 0:
        sys.exit(f"error: `{program.name}` ended with exit code {child.returncode}")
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
        directory = pathlib.Path(scratch).resolve()
        for part in (ROOT / "compiler").iterdir():
            if part.is_dir():
                (directory / part.name).symlink_to(part)
        for name, source in (("places", PLACES), ("labels", LABELS)):
            (directory / f"{name}.ty").write_text(source)
            build = [typhoon, "build", "-O2", str(directory / f"{name}.ty"), "-o", str(directory / name)]
            subprocess.run(build, check=True)
        files = directory / "files"
        files.mkdir()
        # The compiler lists the directory of every program, so that has the same size in
        # both. The server has something to say about each file.
        for i in range(ENTRIES):
            (files / f"p{i}.ty").write_text("fn main() { wrong; }\n")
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
                    (f"{size // 1024} KiB, {n}", lambda size=size, n=n: compiled(directory / "places", size, n))
                    for size, n in ((MIB // 2, 250), (MIB, 500))
                ],
            ),
            (
                "labels",
                [(f"{n:,}", lambda n=n: compiled(directory / "labels", n, n)) for n in (20_000, 40_000)],
            ),
            ("entries", [(f"{n:,}", lambda n=n: entries(typhoon, files, n)) for n in (ENTRIES // 2, ENTRIES)]),
        ]
        _, idle = median(lambda: serve(typhoon, b""), args.runs)
        idle_programs = {
            name: median(lambda name=name: compiled(directory / name, 8, 1), args.runs)[1]
            for name in ("places", "labels")
        }
        failed = False
        print("| case | small | large | time | ratio | memory | ratio |\n|---|---|---|---|---|---|---|")
        for name, ((small, run_small), (large, run_large)) in cases:
            base = idle_programs.get(name, idle)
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
