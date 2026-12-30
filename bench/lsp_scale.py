#!/usr/bin/env python3
"""Does the work of `typhoon lsp` grow with what it is given, and no faster?

Each case is measured at one size and at twice that size, both within the limits of the
server (more than that is refused, which costs next to nothing). The larger one may take
at most `--limit` times as long, and as much memory on top of what an idle server has:

    frames       messages in a row that need no answer
    escapes      one message, nearly all of it escapes in a string
    elements     one message, nearly all of it elements of one array
    places       places on one long line that become UTF-16 positions
    names        so many modules that are looked for in a directory with as many files
    labels       a function that is declared again and again, for a client that has the
                 place of the first one, behind so many spaces, in the text of each message
    shared       the same in a module that is not open, and that two programs import
    entries      so many programs of one small file, all of them checked
    documents    the same with as many open documents that belong to none of them
    open         an open file that imports another module than before, next to so many others
    programs     the same with one of so many programs in a directory, all of which import a
                 module with so many others below it
    missing      an open file with so many imports that nobody can find, below so many
                 directories, neither of which has been saved yet
    questions    where a function is declared, asked right after a change of the open module
                 with so many of them, which so many programs import
    handed       so many of the programs, one after another, each of which takes over a small
                 open module from one that also has a large module, with so many functions

and those of `lsp_scale_nav.py`, about requests that look into every program.

    python3 bench/lsp_scale.py --typhoon target/release/typhoon

`places`, `names`, `labels` and `shared` measure the modules in `compiler/lsp/` in a program of its
own: the server never sends more than 200 diagnostics for one file, and spends most of its
time on checking. What a measurement has found is checked before its time counts, and all
of them together have `--timeout` seconds. Python 3 standard library only.
"""

from __future__ import annotations

import argparse
import contextlib
import gc
import json
import os
import pathlib
import signal
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from typing import BinaryIO, Callable, Iterator

ROOT = pathlib.Path(__file__).resolve().parent.parent
MIB = 1 << 20

# The largest message that the server reads.
MAX_BODY = 16 * MIB

# So many programs there are for `entries`, and for `documents` as many documents as well.
ENTRIES = 800
DOCUMENTS = 400

# And so many for `programs`, with five times as many modules below the one that they share.
PROGRAMS = 400

# And so many for `questions`, with twenty functions for each in the module that they share.
ASKED = 100

# And so many for `handed`, with four hundred functions for each in the large module.
HANDED = 20

# The server waits so long for the next change before it checks anything, in seconds. That
# is not work, and would make the ratios look better than they are.
DEBOUNCE = 0.15

# The heap grows in steps, and stays as it is in between: 600 programs and documents take
# 25 MiB, and so do 1,600. Less than this says nothing about how it grows.
HEAP_STEP = 16 * MIB

# At most so many diagnostics the server sends for one file.
MAX_DIAGNOSTICS = 200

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

# A program for `names`: how many files there are. As many modules are looked for by their
# names, by names in another case and by others, and what is below each of them as well,
# which is three modules for the first one.
NAMES = """\
import ast.types.Ident;
import ast.types.Path;
import diag.types as diag_types;
import loader.provider.MemoryProvider;
import loader.provider.SourceProvider;
import loader.resolve.LoadMode;
import loader.resolve.Resolver;
import std.env;
import std.io;
import std.time;
import stdsrc.mod.StdSources;

fn main() {
    let count = int.parse(env.args()[0]).expect("a number of files");
    let files = MemoryProvider.new();
    for i in range(count) {
        files.add(f"/d/m{i}.ty", "");
    }
    for i in range(3) {
        files.add(f"/d/m0/x{i}.ty", "");
    }
    let diags = diag_types.DiagnosticBag.new();
    let provider = SourceProvider.memory(files);
    let resolver = Resolver.new(provider, LoadMode.Path, StdSources.production(), "/d", diags);
    # The directories are read before the start.
    let mut below = len(resolver.submodules("m0"));
    let mut found = 0;
    let start = time.monotonic_ns();
    for i in range(count) {
        below += len(resolver.submodules(f"m{i}"));
        for name in [f"m{i}", f"M{i}", f"x{i}"] {
            if resolver.resolve(Path.new([Ident.new(name, (0, 0, 0))]), "", False) is not None {
                found += 1;
            }
        }
    }
    let taken = time.monotonic_ns() - start;
    let similar = len([diag for diag in diags.items if len(diag.helps) > 0]);
    print(f"{taken} {below} {found} {similar} {len(diags.items)}");
    # The memory is read before the end.
    let _ = io.read_stdin();
}
"""

# A program for `labels` and `shared`: how many spaces there are, how many functions after
# them, and a directory. Without one the text is that of a document, else that of a module
# in there, which is not open. It prints how long that took and how many diagnostics each
# root has found, and in the next line the last message to the client.
LABELS = """\
import lsp.documents;
import lsp.project.Entry;
import lsp.project.Project;
import lsp.session.Session;
import lsp.uri;
import std.env;
import std.fs;
import std.io;
import std.time;

fn main() {
    let args = env.args();
    let spaces = int.parse(args[0]).expect("a number of spaces");
    let count = int.parse(args[1]).expect("a number of functions");
    let line = "fn a() {}\\n";
    let text = "".join([" " for _ in range(spaces)]) + "".join([line for _ in range(count + 1)]);
    let mut session = Session.new([], Project(entries=[]), False, True);
    if len(args) == 2 {
        session.open("untitled:u", 1, text, False, 0);
    } else {
        fs.write_text(f"{args[2]}/u.ty", text).expect("write the module");
        let entries = [Entry(path=path) for path in ["a.ty", "b.ty"]];
        let folder = documents.folder_at(uri.from_path(args[2])).expect("a folder");
        session = Session.new([folder], Project(entries=entries), False, True);
        session.files_changed(0);
    }
    let later = 1000000000000;
    let start = time.monotonic_ns();
    while True {
        let root = session.jobs.next(later);
        if root is None {
            break;
        }
        let _ = session.check(root, later);
    }
    let taken = time.monotonic_ns() - start;
    let mut found = "";
    for root in session.ledger.by_root {
        let mut sum = 0;
        for file in session.ledger.by_root[root].values() {
            sum += len(file.items);
        }
        found = f"{found} {sum}";
    }
    print(f"{taken}{found}");
    print(session.outbox[-1]);
    # The memory is read before the end.
    let _ = io.read_stdin();
}
"""


class Failure(Exception):
    """A measurement that does not count."""


class Deadline:
    """The time that is left for everything."""

    def __init__(self, seconds: float) -> None:
        self.seconds = seconds
        self.end = time.monotonic() + seconds

    def left(self) -> float:
        return max(0.0, self.end - time.monotonic())

    @contextlib.contextmanager
    def process(self, *argv: object, stderr: int | None = subprocess.DEVNULL) -> Iterator[subprocess.Popen[bytes]]:
        """The program `argv` with a pipe at both ends. It is gone afterwards, whatever
        happens: in time it ends by itself, and with 0, and else it is killed, so that
        nobody waits for it, neither to read nor to write. So is everything that it has
        started, which would have the pipes as well."""
        command = [str(arg) for arg in argv]
        child = subprocess.Popen(
            command,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=stderr,
            start_new_session=True,
        )
        late = threading.Event()

        def kill() -> None:
            with contextlib.suppress(ProcessLookupError, PermissionError):
                os.killpg(child.pid, signal.SIGKILL)

        def stop() -> None:
            late.set()
            kill()

        timer = threading.Timer(self.left(), stop)
        timer.daemon = True
        timer.start()
        try:
            yield child
            child.stdin.close()
            child.stdout.read()
            if child.wait() != 0 and not late.is_set():
                raise Failure(f"`{command[0]}` ended with exit code {child.returncode}")
        except (OSError, ValueError, Failure):
            # A pipe breaks when the process is killed, and half a message is none.
            if not late.is_set():
                raise
        finally:
            timer.cancel()
            if child.returncode is None:
                kill()
                child.wait()
            for pipe in (child.stdin, child.stdout):
                with contextlib.suppress(OSError):
                    pipe.close()
        if late.is_set():
            raise Failure(f"there is no result after {self.seconds:g} seconds")


def frame(body: bytes) -> bytes:
    return b"Content-Length: %d\r\n\r\n%s" % (len(body), body)


def message(method: str, params: object, number: int | None = None) -> bytes:
    fields = {"jsonrpc": "2.0", "method": method, "params": params}
    if number is not None:
        fields["id"] = number
    return frame(json.dumps(fields).encode())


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


def read(stream: BinaryIO) -> dict:
    """The next message of the server."""
    head = stream.readline()
    if not head:
        raise Failure("the server has closed its output")
    body = stream.read(int(head.removeprefix(b"Content-Length: ")) + 2)
    return json.loads(body)


class Server:
    """A client of the server `child`."""

    def __init__(self, child: subprocess.Popen[bytes]) -> None:
        self.child = child
        self.requests = 0
        self.writer: threading.Thread | None = None

    def send(self, load: bytes) -> None:
        """Writes `load` on a thread of its own: the server may have something to say
        before it has read all of it, and nobody would listen."""
        before = self.writer

        def write() -> None:
            if before is not None:
                before.join()
            # Whoever waits for an answer sees that the process is gone.
            with contextlib.suppress(OSError, ValueError):
                self.child.stdin.write(load)
                self.child.stdin.flush()

        self.writer = threading.Thread(target=write, daemon=True)
        self.writer.start()

    def ask(self, method: str, params: object, before: bytes = b"") -> dict:
        """Sends `before` and a request, and waits for the answer to that."""
        self.requests += 1
        self.send(before + message(method, params, self.requests))
        while (answer := read(self.child.stdout)).get("id") != self.requests:
            pass
        return answer

    def expect(self, parts: dict[str, list[str]]) -> None:
        """Waits until each of these documents, and no other, has been told of as many
        diagnostics as it has parts, each with that part in it."""
        missing = set(parts)
        while missing:
            uri, said = diagnostics_in(read(self.child.stdout))
            wanted = parts.get(uri)
            if wanted is None or len(said) != len(wanted) or any(part not in text for part, text in zip(wanted, said)):
                raise Failure(f"expected {wanted} for one of {len(parts)} files, not {said} for {uri}")
            missing.discard(uri)

    def wait_for(self, words: dict[str, str]) -> None:
        """Until a diagnostic with these words was sent for each of the documents `words`."""
        missing = dict(words)
        while missing:
            told, said = diagnostics_in(read(self.child.stdout))
            if any(missing.get(told, "nothing") in text for text in said):
                del missing[told]

    def stop(self) -> None:
        self.ask("shutdown", None)


def serve(deadline: Deadline, typhoon: str, load: bytes) -> tuple[float, int]:
    """How long the server takes for `load`, and its peak memory."""
    with deadline.process(typhoon, "lsp") as child:
        server = Server(child)
        server.ask("initialize", {})
        start = time.monotonic()
        # An array has an answer, which says that it is no message.
        server.ask("scale/end", {}, load)
        seconds = time.monotonic() - start
        memory = peak(child.pid)
        server.stop()
    return seconds, memory


def refresh(
    deadline: Deadline, typhoon: str, directory: pathlib.Path, entries: int, documents: int
) -> tuple[float, int]:
    """How long the server takes to check so many programs and so many documents again after
    all the programs have changed on disk, and its peak memory."""
    names = [f"p{i}.ty" for i in range(entries)]
    files = {(directory / name).as_uri() for name in names}

    def change(name: str) -> None:
        for path in names:
            (directory / path).write_text(f"fn main() {{ {name}; }}\n")

    change("before")
    params = {"rootUri": directory.as_uri(), "initializationOptions": {"entries": names}}
    texts = {f"untitled:{i}": "fn main() { before; }\n" for i in range(documents)}
    with deadline.process(typhoon, "lsp") as child:
        server = Server(child)
        server.ask("initialize", params)
        opened = [{"uri": uri, "version": 1, "text": text} for uri, text in texts.items()]
        # All at once, so that everything is checked only once, and then nothing is left.
        server.send(b"".join(message("textDocument/didOpen", {"textDocument": each}) for each in opened))
        server.expect(dict.fromkeys(files | set(texts), ["`before`"]))
        change("after")
        start = time.monotonic()
        server.send(message("workspace/didChangeWatchedFiles", {"changes": []}))
        server.expect(dict.fromkeys(files, ["`after`"]))
        seconds = time.monotonic() - start - DEBOUNCE
        memory = peak(child.pid)
        server.stop()
    return seconds, memory


def reopen(
    deadline: Deadline, typhoon: str, directory: pathlib.Path, count: int, below: int = 0
) -> tuple[float, int]:
    """How long the server takes to check one of `count` files in a directory after it has
    changed what it imports, and its peak memory.

    They are open, or else, if there are modules `below` the one that they all import,
    programs of which only that one is open. Each of them uses the last of those modules
    without an import, so what it is told shows whether it has seen all of them."""
    directory.mkdir(exist_ok=True)
    for name in ("u", "v", "w"):
        (directory / f"{name}.ty").write_text("")
    names = [f"p{i}.ty" for i in range(count)]
    uris = [(directory / name).as_uri() for name in names]
    entries, first, use, there, gone = [], "", "", [], []
    if below:
        modules_below = [directory / "pkg" / f"{'m' * 100}{i:04}.ty" for i in range(below)]
        modules_below[0].parent.mkdir(exist_ok=True)
        for path in [directory / "pkg.ty", *modules_below]:
            path.write_text("")
        last = max(modules_below)
        entries, first, use = names, "import pkg;\n", f" pkg.{last.stem}();"
        there, gone = [f"import it with `import pkg.{last.stem}`"], [f"no file `pkg/{last.name}` exists"]

    def text_with(module: str, name: str) -> str:
        return f"{first}import {module};\nfn main() {{ {name};{use} }}\n"

    for name in entries:
        (directory / name).write_text(text_with("u", "before"))
    with deadline.process(typhoon, "lsp") as child:
        server = Server(child)
        server.ask("initialize", {"rootUri": directory.as_uri(), "initializationOptions": {"entries": entries}})
        opened = [{"uri": uri, "version": 1, "text": text_with("u", "before")} for uri in uris]
        shown = opened[:1] if entries else opened
        server.send(b"".join(message("textDocument/didOpen", {"textDocument": each}) for each in shown))
        server.expect(dict.fromkeys(uris, ["`before`", *there]))
        versions = iter(range(2, 100))

        def change(others: list[str], hint: list[str]) -> tuple[float, int]:
            version = next(versions)
            text = text_with("vw"[version % 2], f"in_{version}")
            start = time.monotonic()
            document = {"uri": uris[0], "version": version}
            server.send(
                message("textDocument/didChange", {"textDocument": document, "contentChanges": [{"text": text}]})
            )
            server.expect(dict.fromkeys(others, ["`before`", *hint]) | {uris[0]: [f"`in_{version}`", *hint]})
            return time.monotonic() - start - DEBOUNCE, 0

        seconds, _ = quickest(lambda: change([], there))
        memory = peak(child.pid)
        if below:
            # Every program has to notice, and only that one is changed.
            last.unlink()
            change(uris[1:], gone)
        server.stop()
    return seconds, memory


def modules(count: int) -> list[str]:
    """The names of so many modules that are nowhere."""
    return [f"x.v{i}" for i in range(count)]


def missing(deadline: Deadline, typhoon: str, directory: pathlib.Path, count: int, depth: int) -> tuple[float, int]:
    """How long the server takes to look for `count` modules from below `depth` directories
    that are not there, and its peak memory."""
    names = modules(count)
    uri = directory.joinpath(*["d"] * depth, "p.ty").as_uri()
    text = "".join(f"import {name};\n" for name in names) + "fn main() {}\n"
    with deadline.process(typhoon, "lsp") as child:
        server = Server(child)
        server.ask("initialize", {"rootUri": directory.as_uri()})
        start = time.monotonic()
        server.send(message("textDocument/didOpen", {"textDocument": {"uri": uri, "version": 1, "text": text}}))
        told = read(child.stdout)
        seconds = time.monotonic() - start - DEBOUNCE
        memory = peak(child.pid)
        check_missing(told, uri, names)
        server.stop()
    return seconds, memory


def questions(
    deadline: Deadline, typhoon: str, directory: pathlib.Path, programs: int, functions: int
) -> tuple[float, int]:
    """How long the server takes to tell where the last of so many functions is, right after
    the open module that has them was changed, and its peak memory once every program that
    imports the module was checked. One of them is asked, and nobody waits for the others."""
    directory.mkdir(exist_ok=True)
    names = [f"p{i}.ty" for i in range(programs)]

    def change(step: str) -> None:
        # Each has a mistake of its own. The first one calls `same` with something else.
        for i, path in enumerate(names):
            value = '""' if i == 0 else i
            (directory / path).write_text(f"import u;\nfn main() {{ u.same({value}); {step}{i}; }}\n")

    change("before")
    text = "".join(f"pub fn f{i}(a: int) -> int {{ a }}\n" for i in range(functions))
    text += f"fn last() {{ f{functions - 1}(0); }}\npub fn same<T>(x: T) -> T {{ x }}\n"
    (directory / "u.ty").write_text(text)
    uri = (directory / "u.ty").as_uri()
    document = {"uri": uri, "version": 1, "text": text}
    versions = iter(range(2, 100))
    with deadline.process(typhoon, "lsp") as child:
        server = Server(child)
        server.ask("initialize", {"rootUri": directory.as_uri(), "initializationOptions": {"entries": names}})
        server.send(message("textDocument/didOpen", {"textDocument": document}))

        uris = [(directory / name).as_uri() for name in names]
        # Before that the module has a root of its own, and no program is asked about it.
        server.wait_for({uri: f"`before{i}`" for i, uri in enumerate(uris)})

        def ask() -> tuple[float, int]:
            version = next(versions)
            changed = {
                "textDocument": {"uri": uri, "version": version},
                "contentChanges": [{"text": "\n" * version + text}],
            }
            at = {"line": version + functions, "character": len("fn last() { ")}
            start = time.monotonic()
            answer = server.ask(
                "textDocument/definition",
                {"textDocument": {"uri": uri}, "position": at},
                message("textDocument/didChange", changed),
            )
            seconds = time.monotonic() - start
            check_place(answer, uri, version + functions - 1, f"f{functions - 1}")
            # Nobody else can know this: `x` is an `int` for the others, and nothing for `u`.
            at = {"line": version + functions + 1, "character": len("pub fn same<T>(x: T) -> T { ")}
            check_shown(server.ask("textDocument/hover", {"textDocument": {"uri": uri}, "position": at}), "x: str")
            return seconds, 0

        seconds, _ = quickest(ask)
        change("after")
        server.send(message("workspace/didChangeWatchedFiles", {"changes": []}))
        server.wait_for({uri: f"`after{i}`" for i, uri in enumerate(uris)})
        memory = peak(child.pid)
        server.stop()
    return seconds, memory


def handed(
    deadline: Deadline, typhoon: str, directory: pathlib.Path, programs: int, functions: int
) -> tuple[float, int]:
    """How long the server takes to check so many programs, one after another, and its peak
    memory. Each of them has just begun to import a small open module of its own. Until then
    another program was asked about all of these, and it goes on being asked about a large one
    with so many functions. How large that is must not matter to anybody else.

    There are always as many programs. A check looks at the directory and at the others, so it
    takes longer the more of them there are, as in `open`."""
    directory.mkdir(exist_ok=True)
    everybody = range(HANDED)
    small = "pub fn same<T>(x: T) -> T { x }\n"
    # Twenty names in each.
    large = "".join(f"pub fn f{i}(a: int) -> int {{ {' + '.join(['a'] * 18)} }}\n" for i in range(functions))
    large += f"fn last() {{ f{functions - 1}(0); }}\n"
    last = "".join(f"import u{i};\n" for i in everybody) + "import large;\nfn main() {"
    last += "".join(f" u{i}.same({i});" for i in everybody) + " before; }\n"
    texts = {f"p{i}.ty": f"fn main() {{ before{i}; }}\n" for i in everybody}
    entries = [*texts, "last.ty"]
    texts |= {f"u{i}.ty": small for i in everybody} | {"large.ty": large, "last.ty": last}
    # The server may check the entries before it hears of any document. What it says then must
    # not be taken for an answer about the documents, so other names are missing on disk.
    for name, text in texts.items():
        (directory / name).write_text(text.replace("before", "on_disk"))
    uris = {name: (directory / name).as_uri() for name in texts}
    with deadline.process(typhoon, "lsp") as child:
        server = Server(child)
        server.ask("initialize", {"rootUri": directory.as_uri(), "initializationOptions": {"entries": entries}})
        opened = [{"uri": uris[name], "version": 1, "text": text} for name, text in texts.items()]
        server.send(b"".join(message("textDocument/didOpen", {"textDocument": each}) for each in opened))
        # `last.ty` is opened last. So all of them are open when its new text is checked, and
        # that program has the names of every module.
        server.wait_for({uris[f"p{i}.ty"]: f"`before{i}`" for i in everybody} | {uris["last.ty"]: "`before`"})

        def ask(method: str, name: str, line: int, character: int, before: bytes = b"") -> dict:
            at = {"textDocument": {"uri": uris[name]}, "position": {"line": line, "character": character}}
            return server.ask(method, at, before)

        seconds = 0.0
        for i in range(programs):
            text = f'import u{i};\nfn main() {{ u{i}.same(""); }}\n'
            document = {"uri": uris[f"p{i}.ty"], "version": 2}
            changed = message("textDocument/didChange", {"textDocument": document, "contentChanges": [{"text": text}]})
            start = time.monotonic()
            answer = ask("textDocument/definition", f"p{i}.ty", 1, text.index("same") - text.index("fn"), changed)
            seconds += time.monotonic() - start
            check_place(answer, uris[f"u{i}.ty"], 0, "same")
            # It is an `int` for the other program.
            check_shown(ask("textDocument/hover", f"u{i}.ty", 0, small.index("x }")), "x: str")
        answer = ask("textDocument/definition", "large.ty", functions, len("fn last() { "))
        check_place(answer, uris["large.ty"], functions - 1, f"f{functions - 1}")
        memory = peak(child.pid)
        server.stop()
    return seconds, memory


def check_place(answer: dict, uri: str, line: int, name: str) -> None:
    """Whether `answer` is all of `name`, a function that is declared in this line of `uri`."""
    begin = len("pub fn ")
    start, end = ({"line": line, "character": at} for at in (begin, begin + len(name)))
    if answer.get("result") != {"uri": uri, "range": {"start": start, "end": end}}:
        raise Failure(f"{str(answer)[:200]} is not `{name}` in line {line} of {uri}")


def check_shown(answer: dict, code: str) -> None:
    """Whether `answer` shows the declaration `code` first."""
    result = answer.get("result")
    contents = result.get("contents") if isinstance(result, dict) else None
    shown = contents.get("value") if isinstance(contents, dict) else None
    if not isinstance(shown, str) or not shown.startswith(f"```typhoon\n{code}\n```"):
        raise Failure(f"{str(answer)[:200]} does not show `{code}`")


def run_program(deadline: Deadline, program: pathlib.Path, *args: object) -> tuple[float, int, list[int], bytes]:
    """The seconds that `program` says it has taken, its peak memory, the other numbers in
    the first line that it prints, and the rest."""
    with deadline.process(program, *args) as child:
        numbers = [int(word) for word in child.stdout.readline().split()]
        memory = peak(child.pid)
        child.stdin.close()
        rest = child.stdout.read()
    if not numbers:
        raise Failure(f"`{program.name}` has printed nothing")
    return numbers[0] / 1e9, memory, numbers[1:], rest


def places(deadline: Deadline, program: pathlib.Path, size: int, count: int) -> tuple[float, int]:
    seconds, memory, found, _ = run_program(deadline, program, size, count)
    # Every eight bytes have seven characters, of which the first one takes two.
    offsets = [size // 8 * 8 // count * i for i in range(count)]
    expected = sum(at // 8 * 7 + max(0, at % 8 - 1) for at in offsets)
    if found != [expected]:
        raise Failure(f"`places` is wrong: the sum is {found}, not {expected}")
    return seconds, memory


def names(deadline: Deadline, program: pathlib.Path, count: int) -> tuple[float, int]:
    seconds, memory, found, _ = run_program(deadline, program, count)
    if found != [6, count, count, 2 * count]:
        raise Failure(f"`names` is wrong: {found} for {count} files")
    return seconds, memory


def labels(
    deadline: Deadline, program: pathlib.Path, count: int, directory: pathlib.Path | None = None
) -> tuple[float, int]:
    where = [] if directory is None else [directory]
    seconds, memory, found, last = run_program(deadline, program, count, count, *where)
    expected = [count] * (1 + len(where))
    if found != expected:
        raise Failure(f"`labels` is wrong: {found} diagnostics, not {expected}")
    try:
        told = json.loads(last)
    except ValueError:
        raise Failure(f"this is no message: {last[:200]!r}") from None
    check_sent(told, "untitled:u" if directory is None else (directory / "u.ty").as_uri(), count)
    return seconds, memory


def diagnostics_in(told: object) -> tuple[str, list[str]]:
    """The document that the message `told` is about, and what its diagnostics say."""
    if isinstance(told, dict) and told.get("method") == "textDocument/publishDiagnostics":
        params = told.get("params")
        if isinstance(params, dict):
            uri, found = params.get("uri"), params.get("diagnostics")
            if isinstance(uri, str) and isinstance(found, list) and all(isinstance(item, dict) for item in found):
                said = [item.get("message") for item in found]
                # Whatever else is there says nothing, whichever words are in it.
                if all(isinstance(text, str) for text in said):
                    return uri, said
    raise Failure(f"this is not about any diagnostics: {str(told)[:200]}")


def check_sent(told: object, uri: str, count: int) -> list[str]:
    """Whether the message `told` is about `count` diagnostics for `uri`. Returns what those
    say that it has: if there are too many, the last one tells how many are left out."""
    about, said = diagnostics_in(told)
    shown = min(count, MAX_DIAGNOSTICS)
    if (about, len(said)) != (uri, shown):
        raise Failure(f"{len(said)} diagnostics were sent for {about}, not {shown} for {uri}")
    if count > shown:
        last, expected = said.pop(), f"{count - shown + 1} more diagnostics in this file are not shown"
        if last != expected:
            raise Failure(f"the last diagnostic is {last!r}, not {expected!r}")
    return said


def check_missing(told: object, uri: str, names: list[str]) -> None:
    """Whether the message `told` says about `uri` that all of the modules `names` are missing."""
    for name, said in zip(names, check_sent(told, uri, len(names))):
        if f"cannot find module or item `{name}`" not in said:
            raise Failure(f"{said!r} is not about the missing module `{name}`")


def quickest(measure: Callable[[], tuple[float, int]], runs: int = 5) -> tuple[float, int]:
    """The least time of some, and the usual peak memory. A processor that has been idle, as it
    is while the server waits for a pause, may be three times slower at first, which matters if
    there is little to do. How much memory the quickest one takes says nothing about the others."""
    taken = [measure() for _ in range(runs)]
    return min(t for t, _ in taken), int(statistics.median(m for _, m in taken))


def median(measure: Callable[[], tuple[float, int]], runs: int) -> tuple[float, int]:
    taken = [measure() for _ in range(runs)]
    return statistics.median(t for t, _ in taken), int(statistics.median(m for _, m in taken))


def build(deadline: Deadline, typhoon: str, directory: pathlib.Path) -> None:
    """Makes `places`, `names` and `labels` in `directory`, with the modules of the compiler."""
    for part in (ROOT / "compiler").iterdir():
        if part.is_dir():
            (directory / part.name).symlink_to(part)
    for name, source in (("places", PLACES), ("names", NAMES), ("labels", LABELS)):
        path = directory / f"{name}.ty"
        path.write_text(source)
        # The compiler starts others, such as the linker. What is wrong is for whoever reads
        # this, so that is not left out.
        with deadline.process(typhoon, "build", "-O2", path, "-o", directory / name, stderr=None):
            pass


def measure(deadline: Deadline, typhoon: str, directory: pathlib.Path, runs: int, limit: float) -> bool:
    """Prints a line for every case. Whether all of them are within the limit."""
    build(deadline, typhoon, directory)
    module = directory / "module"
    module.mkdir()
    for name in ("a", "b"):
        (module / f"{name}.ty").write_text("import u;\n\nfn main() {}\n")
    # The compiler lists the directory of every program, so that has the same size in both.
    files = directory / "files"
    files.mkdir()
    for i in range(ENTRIES):
        (files / f"p{i}.ty").write_text("")

    in_server = lambda load: serve(deadline, typhoon, load)
    program = directory / "labels"
    # What each is measured at, in words, and how. What the memory is compared with is the
    # smallest of the same kind.
    idle = {
        "server": lambda: in_server(b""),
        "places": lambda: places(deadline, directory / "places", 8, 1),
        "names": lambda: names(deadline, directory / "names", 1),
        "labels": lambda: labels(deadline, program, 1),
    }
    idle = {name: median(run, runs)[1] for name, run in idle.items()}
    cases = [
        ("frames", "server", [(f"{n:,}", lambda n=n: in_server(frames(n))) for n in (50_000, 100_000)]),
        (
            "escapes",
            "server",
            [(f"{n // MIB} MiB", lambda n=n: in_server(escapes(n))) for n in (MAX_BODY // 2, MAX_BODY)],
        ),
        ("elements", "server", [(f"{n:,}", lambda n=n: in_server(elements(n))) for n in (99_999, 199_998)]),
        (
            "places",
            "places",
            [
                (f"{size // 1024} KiB, {n}", lambda size=size, n=n: places(deadline, directory / "places", size, n))
                for size, n in ((MIB // 2, 250), (MIB, 500))
            ],
        ),
        (
            "names",
            "names",
            [(f"{n:,}", lambda n=n: names(deadline, directory / "names", n)) for n in (5_000, 10_000)],
        ),
        ("labels", "labels", [(f"{n:,}", lambda n=n: labels(deadline, program, n)) for n in (20_000, 40_000)]),
        (
            "shared",
            "labels",
            [(f"{n:,}", lambda n=n: labels(deadline, program, n, module)) for n in (20_000, 40_000)],
        ),
        (
            "entries",
            "server",
            [(f"{n:,}", lambda n=n: refresh(deadline, typhoon, files, n, 0)) for n in (ENTRIES // 2, ENTRIES)],
        ),
        (
            "documents",
            "server",
            [(f"2 x {n:,}", lambda n=n: refresh(deadline, typhoon, files, n, n)) for n in (DOCUMENTS // 2, DOCUMENTS)],
        ),
        (
            "open",
            "server",
            [
                (f"{n:,}", lambda n=n: reopen(deadline, typhoon, directory / f"open{n}", n))
                for n in (DOCUMENTS // 2, DOCUMENTS)
            ],
        ),
        (
            "programs",
            "server",
            [
                (f"{n:,}, {5 * n:,} below", lambda n=n: reopen(deadline, typhoon, directory / f"programs{n}", n, 5 * n))
                for n in (PROGRAMS // 2, PROGRAMS)
            ],
        ),
        (
            "missing",
            "server",
            [
                (
                    f"{n:,}, {depth} deep",
                    lambda n=n, depth=depth: quickest(lambda: missing(deadline, typhoon, module, n, depth)),
                )
                for n, depth in ((1_000, 200), (2_000, 400))
            ],
        ),
        (
            "questions",
            "server",
            [
                (
                    f"{n:,}, {20 * n:,} each",
                    # One server is up to half slower than the next one, however often it is asked.
                    lambda n=n: quickest(lambda: questions(deadline, typhoon, directory / f"asked{n}", n, 20 * n)),
                )
                for n in (ASKED // 2, ASKED)
            ],
        ),
        (
            "handed",
            "server",
            [
                (
                    f"{n:,}, {400 * n:,} functions",
                    lambda n=n: quickest(lambda: handed(deadline, typhoon, directory / f"handed{n}", n, 400 * n)),
                )
                for n in (HANDED // 2, HANDED)
            ],
        ),
    ]
    within = True
    print("| case | small | large | time | ratio | memory | ratio |\n|---|---|---|---|---|---|---|")
    for name, kind, ((small, run_small), (large, run_large)) in cases:
        (time_small, peak_small), (time_large, peak_large) = (median(run, runs) for run in (run_small, run_large))
        more_small, more_large = (max(m - idle[kind], HEAP_STEP) for m in (peak_small, peak_large))
        time_ratio, memory_ratio = time_large / time_small, more_large / more_small
        within &= time_ratio <= limit and memory_ratio <= limit
        print(
            f"| {name} | {small} | {large} "
            f"| {time_small * 1e3:.1f} -> {time_large * 1e3:.1f} ms | {time_ratio:.2f} "
            f"| {peak_small / MIB:.0f} -> {peak_large / MIB:.0f} MiB | {memory_ratio:.2f} |",
            flush=True,
        )
    return within


def main() -> None:
    # That one needs this one.
    import lsp_scale_nav

    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--typhoon", default=str(ROOT / "target/release/typhoon"))
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--limit", type=float, default=2.5)
    parser.add_argument("--timeout", type=float, default=600, help="for everything, in seconds [default: 600]")
    args = parser.parse_args()
    typhoon = str(pathlib.Path(args.typhoon).resolve())
    # `timeit` does the same. A long answer is many objects, and to look through all of them for
    # garbage takes as long as some of the requests do.
    gc.disable()
    with tempfile.TemporaryDirectory() as scratch:
        try:
            given = (Deadline(args.timeout), typhoon, pathlib.Path(scratch).resolve(), args.runs, args.limit)
            within = measure(*given)
            within &= lsp_scale_nav.measure(*given)
        except Failure as failure:
            sys.exit(f"error: {failure}")
    if not within:
        sys.exit(f"error: twice the size takes more than {args.limit} times as much")


if __name__ == "__main__":
    # `lsp_scale_nav` knows this module by its name, and there should be only one `Failure`.
    import lsp_scale

    lsp_scale.main()
