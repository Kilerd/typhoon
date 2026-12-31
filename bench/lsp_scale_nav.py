"""The cases of lsp_scale.py that ask `typhoon lsp` for outlines, uses, new names, and what can be
written somewhere.

A request for uses or a new name looks into every program that has the name, one with each step.
Again only one thing is twice as large at a time:

    outline             declarations in one file
    outline_flat        fields with the long name of their type, for a client without trees
    refs_programs       programs that load the module with the name
    refs_shared         programs with the same generic function, in which the name is used
    refs_uses           uses in one file, half of them in one line
    refs_long_uri       uses in a file with a path of a thousand bytes
    refs_meanings_m     places in a generic function that mean another field for each type
    refs_meanings_k     types that it is there for
    refs_meanings_both  both, which is four times the work
    refs_from_generic   types that one such place is there for, in a file of a megabyte for each thousand
    refs_family         implementations of one method, in twenty programs
    rename_sparse_p     programs, of which none but one uses the name
    rename_sparse_f     modules that each program loads as well
    rename_diags        programs with a module that has a lot of mistakes
    rename_impls        methods of other names in the `impl` of other traits
    rename_edits        places that get a name of a thousand bytes
    complete_scope      functions that can be called where nothing is written yet
    complete_members    methods that a value has
    complete_file       functions before the one with the cursor, which are not checked
    complete_broken     functions with a mistake, in the file and in one that it imports
    complete_nested     functions with a mistake, each of which is in the one before, and lines in the last one
    complete_tuple      times that a tuple is put into another one twice
    complete_brackets   brackets before the cursor that nobody has closed
    complete_prefix     functions, and letters of the name that is written, which is longer than theirs
    complete_import     files in the directory that something is imported from
    mixed               programs, while other requests and changes on disk come in between

What such a request keeps from one step to the next is told by the debug log of the server, and
has to be just what is expected. What can be written is found out in one step, and the log says how
often that has loaded the program, and whether it was checked. Some cases have a third size, which is
over one of the limits: then the request has to fail.
"""

from __future__ import annotations

import contextlib
import dataclasses
import io
import pathlib
import re
import subprocess
import time
from typing import Callable, Iterator, Union

import lsp_scale
from lsp_scale import MIB, Deadline, Failure

OUTLINE = "textDocument/documentSymbol"
REFERENCES = "textDocument/references"
RENAME = "textDocument/rename"
HOVER = "textDocument/hover"
COMPLETION = "textDocument/completion"

REQUEST_FAILED = -32803
CONTENT_MODIFIED = -32801

# What the server says when there is more than it can keep, or send.
TOO_MANY = "the name is used in too many places"
TOO_LARGE = "the answer is too large"

# What a client that knows all kinds of symbols is told, and one that says nothing about them.
FUNCTION, FIELD, STRUCT_IN_LIST = 12, 8, 5

# The same for the names that can be written somewhere, and the most of them in an answer.
METHOD_ITEM, FUNCTION_ITEM, FIELD_ITEM, MODULE_ITEM = 2, 3, 5, 9
MOST_ITEMS = 200

# The line of the log about one step of a request that takes several.
STEP = re.compile(r"did (references|rename) (\w+), (\d+) entries, (\d+) bytes, (\d+) ms")
ANY_STEP = re.compile(r"(did|checked) (.*), (\d+) ms")

# How often each server is asked the same, after everything is checked.
ASKED = 3

# How much longer than the longest check any other step of `mixed` may take, in milliseconds. The
# log has no parts of one, and a step may have to wait for a processor.
SLACK_MS = 20

# So many answers about what can be written may come one after the other while a rename waits. The
# server gives four, and the client may have sent three before it knows that the last rename is done.
IN_A_ROW = 7

# So many programs share what `refs_family` looks for.
FAMILY_PROGRAMS = 20


class Client(lsp_scale.Server):
    """A client of the server `child` that takes every answer, and exactly one for each request.
    The server writes its log to the file `log`."""

    def __init__(self, child: subprocess.Popen[bytes], log: pathlib.Path) -> None:
        super().__init__(child)
        self.log = log
        # The answers by the `id` of the request, or `None` as long as there is none.
        self.answers: dict[int, dict | None] = {}

    def request(self, method: str, params: object) -> bytes:
        """A request, which somebody has to send."""
        self.requests += 1
        self.answers[self.requests] = None
        return lsp_scale.message(method, params, self.requests)

    def take(self, told: dict) -> None:
        if "id" not in told:
            return
        number = told["id"]
        if number not in self.answers:
            raise Failure(f"nobody has asked for this: {str(told)[:200]}")
        if self.answers[number] is not None:
            raise Failure(f"request {number} has two answers")
        self.answers[number] = told

    def wait(self, *numbers: int) -> None:
        """Until each of these requests has an answer."""
        while any(self.answers[number] is None for number in numbers):
            self.take(lsp_scale.read(self.child.stdout))

    def ask(self, method: str, params: object, before: bytes = b"") -> dict:
        self.send(before + self.request(method, params))
        number = self.requests
        self.wait(number)
        return self.answers[number]

    def settle(self, uri: str) -> None:
        """Waits until all is checked. A request that has to do so is only done after that."""
        at = {"textDocument": {"uri": uri}, "position": {"line": 0, "character": 0}}
        self.ask(REFERENCES, at)

    def stop(self) -> None:
        """Ends the server, and looks at whatever it has still to say."""
        self.ask("shutdown", None)
        self.writer.join()
        self.child.stdin.close()
        rest = io.BytesIO(self.child.stdout.read())
        while rest.tell() < len(rest.getvalue()):
            self.take(lsp_scale.read(rest))
        self.wait(*self.answers)

    def log_lines(self) -> list[tuple[str, str, int]]:
        """What was checked and done so far, each with the milliseconds that it took."""
        found = ANY_STEP.findall(self.log.read_text(errors="replace"))
        return [(kind, what, int(ms)) for kind, what, ms in found]

    def steps(self) -> list[tuple[str, str, int, int, int]]:
        """Of each step so far: what was asked for, how far it was, how many things and bytes it
        keeps since then, and how many milliseconds it took."""
        found = STEP.findall(self.log.read_text(errors="replace"))
        return [(kind, stage, int(entries), int(size), int(ms)) for kind, stage, entries, size, ms in found]


# ---- What is asked ----


@dataclasses.dataclass(frozen=True)
class Load:
    """Something to ask a server about: `texts` in a directory, by the names of the files."""

    # How large it is, in words.
    size: str
    texts: dict[str, str]
    # Which of them are programs.
    entries: list[str]
    # The one that is open. What is asked about in there comes right after `before`.
    document: str
    before: str = ""
    word: str = ""
    # For `RENAME`.
    new_name: str = ""
    # Other places that have to give the same answer: a file and what is before the name.
    also: tuple[tuple[str, str], ...] = ()
    # How many pairs of methods implement each other, or how many meanings a place has besides the
    # first one.
    links: int = 0
    # What the server says if there is no answer.
    fails: str = ""
    # For `COMPLETION`: how much of the word is in front of the cursor, all that can be written there
    # and what that is, whether the server knows that this is all, and how it finds out.
    typed: int = 0
    offers: tuple[str, ...] = ()
    kind: int = 0
    is_whole: bool = True
    work: str = ""

    def uses(self) -> dict[str, list[tuple[int, int]]]:
        """The lines and columns where `word` is written, by the files that have any. A type has
        fields of its own, so if one of them is asked about, the lines of the others do not count."""
        found = {}
        asked = self.texts[self.document].index(self.before)
        of_type = self.texts[self.document].rfind("\n", 0, asked) + 1
        is_field = self.texts[self.document].startswith("struct ", of_type)
        for name, text in self.texts.items():
            places, start = [], 0
            for number, line in enumerate(text.split("\n")):
                is_asked = name == self.document and start <= asked < start + len(line)
                if self.word in line and (is_asked or not (is_field and line.startswith("struct "))):
                    places += [(number, match.start()) for match in re.finditer(rf"\b{self.word}\b", line)]
                start += len(line) + 1
            if places:
                found[name] = places
        return found

    def position(self, document: str, before: str) -> dict:
        text = self.texts[document]
        at = text.index(before) + len(before)
        return {"line": text.count("\n", 0, at), "character": at - text.rfind("\n", 0, at) - 1}

    def kept(self, directory: pathlib.Path) -> tuple[int, int]:
        """What there is to keep of the uses: one thing for each program, file, use and link, and
        the paths of the files."""
        uses = self.uses()
        entries = max(1, len(self.entries)) + len(uses) + sum(map(len, uses.values())) + self.links
        return entries, sum(len(str(directory / name).encode()) for name in uses)


def spot(line: int, column: int, length: int) -> dict:
    """A range within one line."""
    return {"start": {"line": line, "character": column}, "end": {"line": line, "character": column + length}}


def check_failure(answer: dict, load: Load) -> None:
    error = answer.get("error")
    if not isinstance(error, dict) or (error.get("code"), error.get("message")) != (REQUEST_FAILED, load.fails):
        raise Failure(f"{str(answer)[:200]} does not fail with '{load.fails}'")


def check_equal(found: object, expected: object, what: str) -> None:
    """Whether both lists are the same."""
    if found == expected:
        return
    if not isinstance(found, list):
        raise Failure(f"{str(found)[:200]} is no list of {what}")
    if len(found) != len(expected):
        raise Failure(f"there are {len(found)} {what}, not {len(expected)}")
    at = next(i for i in range(len(found)) if found[i] != expected[i])
    raise Failure(f"number {at} of the {what} is {str(found[at])[:200]}, not {str(expected[at])[:200]}")


class Outline:
    """An outline of functions, one in each line, or of the fields of one type."""

    method = OUTLINE

    def __init__(self, is_flat: bool = False) -> None:
        self.is_flat = is_flat

    def abilities(self) -> dict:
        return {"textDocument": {"documentSymbol": {"hierarchicalDocumentSymbolSupport": not self.is_flat}}}

    def params(self, load: Load) -> dict:
        return {}

    def check(self, answer: dict, load: Load, directory: pathlib.Path) -> None:
        lines = load.texts[load.document].split("\n")[:-1]
        uri = (directory / load.document).as_uri()
        if not self.is_flat:
            expected = [
                {
                    "name": (name := line[3 : line.index("(")]),
                    "detail": "()",
                    "kind": FUNCTION,
                    "range": spot(number, 0, len(line)),
                    "selectionRange": spot(number, 3, len(name)),
                }
                for number, line in enumerate(lines)
            ]
        else:
            parent = lines[0].split()[1]
            whole = {"start": {"line": 0, "character": 0}, "end": {"line": len(lines) - 1, "character": 1}}
            expected = [{"name": parent, "kind": STRUCT_IN_LIST, "location": {"uri": uri, "range": whole}}]
            for number, line in enumerate(lines[1:-1], 1):
                where = {"uri": uri, "range": spot(number, 4, len(line) - 4)}
                name = line[4 : line.index(":")]
                expected.append({"name": name, "kind": FIELD, "location": where, "containerName": parent})
        check_equal(answer.get("result"), expected, "symbols")

    def kept(self, load: Load, directory: pathlib.Path) -> None:
        """Such a request has only one step."""
        return None


class References:
    """All uses of a name, with its declaration."""

    method = REFERENCES

    def abilities(self) -> dict:
        return {}

    def params(self, load: Load) -> dict:
        return {"context": {"includeDeclaration": True}}

    def check(self, answer: dict, load: Load, directory: pathlib.Path) -> None:
        uses = {(directory / name).as_uri(): places for name, places in load.uses().items()}
        expected = [
            {"uri": uri, "range": spot(line, column, len(load.word))}
            for uri in sorted(uses)
            for line, column in uses[uri]
        ]
        check_equal(answer.get("result"), expected, "uses")

    def kept(self, load: Load, directory: pathlib.Path) -> tuple[int, int] | None:
        # Where the limit is met first is nobody's business.
        return None if load.fails == TOO_MANY else load.kept(directory)


class Rename(References):
    """The same places with a new name."""

    method = RENAME

    def params(self, load: Load) -> dict:
        return {"newName": load.new_name}

    def check(self, answer: dict, load: Load, directory: pathlib.Path) -> None:
        result = answer.get("result")
        changes = result.get("changes") if isinstance(result, dict) else None
        if not isinstance(changes, dict):
            raise Failure(f"{str(answer)[:200]} has no changes")
        uses = load.uses()
        check_equal(sorted(changes), sorted((directory / name).as_uri() for name in uses), "changed files")
        for name in uses:
            after = applied(load.texts[name], changes[(directory / name).as_uri()])
            check_equal(after.split("\n"), renamed(load, name).split("\n"), f"lines of {name}")

    def kept(self, load: Load, directory: pathlib.Path) -> tuple[int, int]:
        """Each place is to change as well, and the texts are there until the end, if there is
        any use for them."""
        uses = load.uses()
        entries, size = load.kept(directory)
        texts = 0 if load.fails else sum(len(renamed(load, name).encode()) for name in uses)
        return entries + sum(map(len, uses.values())), size + texts


class Completion(References):
    """What can be written somewhere, in place of `word`."""

    method = COMPLETION

    def params(self, load: Load) -> dict:
        return {}

    def check(self, answer: dict, load: Load, directory: pathlib.Path) -> None:
        result = answer.get("result")
        items = result.get("items") if isinstance(result, dict) else None
        if not isinstance(items, list) or not all(isinstance(item, dict) for item in items):
            raise Failure(f"{str(answer)[:200]} has no names")
        at = load.position(load.document, load.before)
        where = spot(at["line"], at["character"], len(load.word))
        expected = [
            {"label": name, "kind": load.kind, "sortText": f"{n:04}", "textEdit": {"range": where, "newText": name}}
            for n, name in enumerate(sorted(load.offers)[:MOST_ITEMS])
        ]
        # What is said about each of them is not a matter of how many there are.
        check_equal([{k: item[k] for k in item if k != "detail"} for item in items], expected, "names")
        is_incomplete = not load.is_whole or len(load.offers) > MOST_ITEMS
        if result.get("isIncomplete") is not is_incomplete:
            raise Failure(f"isIncomplete is {result.get('isIncomplete')}, not {is_incomplete}")

    def kept(self, load: Load, directory: pathlib.Path) -> None:
        return None


def lines_of(text: str) -> list[tuple[int, int]]:
    """Where each line of `text` starts and ends, without what ends it."""
    lines, start = [], 0
    for end in re.finditer(r"\r\n|\r|\n", text):
        lines.append((start, end.start()))
        start = end.end()
    return [*lines, (start, len(text))]


def offset(text: str, lines: list[tuple[int, int]], at: dict) -> int:
    """The place in `text` that a message calls `at`, by its line and the UTF-16 units before it.
    A server may not name one that is none: a client would take another one."""
    line, units = at["line"], at["character"]
    # `True` is a number as well, but not in JSON.
    if type(line) is not int or type(units) is not int:
        raise Failure(f"{at} has something else than whole numbers")
    if not 0 <= line < len(lines) or units < 0:
        raise Failure(f"{at} is no place in the text")
    start, end = lines[line]
    before = text[start:end].encode("utf-16-le")[: 2 * units]
    if len(before) != 2 * units:
        raise Failure(f"{at} is after the end of its line")
    try:
        return start + len(before.decode("utf-16-le"))
    except UnicodeDecodeError:
        raise Failure(f"{at} is in the middle of a character") from None


def applied(text: str, edits: list) -> str:
    """`text` with the edits of a server, all of which are about the text before."""
    lines = lines_of(text)
    try:
        ranges = [
            (offset(text, lines, edit["range"]["start"]), offset(text, lines, edit["range"]["end"]), edit["newText"])
            for edit in edits
        ]
        parts, last, begun = [], 0, None
        for start, end, new in sorted(ranges):
            if end < start:
                raise Failure(f"an edit ends before it starts: {start} to {end}")
            if start < last or start == begun:
                raise Failure(f"two edits have the same place: {start}")
            parts += [text[last:start], new]
            last, begun = end, start
        return "".join([*parts, text[last:]])
    except (TypeError, KeyError, IndexError, AttributeError):
        raise Failure(f"these are no edits: {str(edits)[:200]}") from None


def renamed(load: Load, name: str) -> str:
    return re.sub(rf"\b{load.word}\b", load.new_name, load.texts[name])


Question = Union[Outline, References]


# ---- The cases ----


@dataclasses.dataclass(frozen=True)
class Case:
    name: str
    question: Question
    # Makes what to ask about, of these two sizes.
    load: Callable[..., Load]
    small: tuple[int, ...]
    large: tuple[int, ...]
    # A size that is over a limit, and what the server says then.
    over: tuple[int, ...] = ()
    why: str = ""
    # How many times the work of the small one the large one is.
    times: int = 2


def lines(count: int, line: Callable[[int], str]) -> str:
    return "".join(f"{line(i)}\n" for i in range(count))


def functions(count: int) -> Load:
    text = lines(count, lambda i: f"fn f{i}() {{}}")
    return Load(f"{count:,}", {"u.ty": text}, [], "u.ty")


def fields(count: int) -> Load:
    parent = "N" * 1000
    text = f"struct {parent} {{\n{lines(count, lambda i: f'    f{i}: int')}}}\n"
    return Load(f"{count:,}", {"u.ty": text}, [], "u.ty")


def programs(count: int) -> Load:
    texts = {f"p{i}.ty": "import u;\nfn main() { u.call(); }\n" for i in range(count)}
    return Load(f"{count:,}", {"u.ty": "pub fn call() {}\n"} | texts, [*texts], "u.ty", "pub fn ", "call")


def shared(count: int) -> Load:
    body = "".join("call(); " for _ in range(500))
    text = f"fn call() {{}}\npub fn same<T>(x: T) -> T {{ {body}x }}\n"
    texts = {f"p{i}.ty": f"import u;\nstruct S{i} {{}}\nfn main() {{ u.same(S{i}()); }}\n" for i in range(count)}
    return Load(f"{count:,}", {"u.ty": text} | texts, [*texts], "u.ty", "fn ", "call")


def calls(count: int, name: str = "u.ty") -> Load:
    text = "fn call() {}\n" + lines(count // 2, lambda i: f"fn f{i}() {{ call(); }}")
    text += f"fn last() {{ {'call(); ' * (count - count // 2)}}}\n"
    return Load(f"{count:,}", {name: text}, [], name, "fn ", "call")


def deep(count: int) -> Load:
    return calls(count, "/".join([*["d" * 198] * 5, "u.ty"]))


def meanings(places: int, types: int) -> Load:
    text = lines(types, lambda i: f"struct S{i} {{ name: int }}")
    text += f"fn generic<T>(x: T) {{ {'x.name; ' * places}}}\n"
    text += lines(types, lambda i: f"fn f{i}(x: S{i}) {{ generic(x); }}")
    return Load(f"{places:,} x {types:,}", {"u.ty": text}, [], "u.ty", "struct S0 { ", "name")


def from_generic(types: int) -> Load:
    """One place that means a field of each type, in a file that grows with them."""
    load = meanings(1, types)
    text = load.texts["u.ty"] + f"# {'long ' * 200}\n" * types
    return dataclasses.replace(load, size=f"{types:,}", texts={"u.ty": text}, before="{ x.", links=types - 1)


def family(count: int, more: int = 0) -> Load:
    """So many implementations of a method, each of which is called, and so many calls more."""
    texts = {"t.ty": "pub trait Act { fn act(self); }\n"}
    each = count // FAMILY_PROGRAMS
    for number in range(FAMILY_PROGRAMS):
        text = "import t.Act;\n" + lines(each, lambda i: f"struct S{i} {{}}\nimpl Act for S{i} {{ fn act(self) {{}} }}")
        text += lines(each, lambda i: f"fn f{i}(x: S{i}) {{ x.act(); {'x.act(); ' * (more // count)}}}")
        texts[f"p{number}.ty"] = text + "fn main() {}\n"
    entries = [f"p{number}.ty" for number in range(FAMILY_PROGRAMS)]
    also = (("p0.ty", "impl Act for S0 { fn "), ("p1.ty", "fn f0(x: S0) { x."))
    size = f"{count:,}" + (f", {count + more:,} calls" if more else "")
    return Load(size, texts, entries, "t.ty", "{ fn ", "act", also=also, links=count)


def sparse(count: int, below: int) -> Load:
    texts = {f"m{i}.ty": lines(20, lambda j: f"pub fn g{j}(a: int) -> int {{ a + {j} }}") for i in range(below)}
    imports = lines(below, lambda i: f"import m{i};")
    texts |= {f"p{i}.ty": f"import u;\n{imports}fn main() {{}}\n" for i in range(count)}
    texts["p0.ty"] = texts["p0.ty"].replace("{}", "{ u.call(); }")
    entries = [f"p{i}.ty" for i in range(count)]
    size = f"{count:,} with {below:,} each"
    return Load(size, {"u.ty": "pub fn call() {}\n"} | texts, entries, "u.ty", "pub fn ", "call", "other")


def mistakes(count: int) -> Load:
    text = "pub fn call() {}\n" + lines(5_000, lambda i: f"fn f{i}() {{ missing{i}; }}")
    texts = {f"p{i}.ty": "import u;\nfn main() { u.call(); }\n" for i in range(count)}
    return Load(f"{count:,}", {"u.ty": text} | texts, [*texts], "u.ty", "pub fn ", "call", "other")


def implementations(count: int) -> Load:
    text = "trait Act { fn act(self); }\nstruct S {}\nimpl Act for S { fn act(self) {} }\nfn f(x: S) { x.act(); }\n"
    # A type of its own for each: to check that one type has so many traits takes much longer.
    text += lines(count, lambda i: f"struct S{i} {{}}\ntrait T{i} {{ fn m{i}(self); }}")
    text += lines(count, lambda i: f"impl T{i} for S{i} {{ fn m{i}(self) {{}} }}")
    return Load(f"{count:,}", {"u.ty": text}, [], "u.ty", "trait Act { fn ", "act", "other", links=1)


def edits(count: int) -> Load:
    return dataclasses.replace(calls(count - 1), size=f"{count:,}", new_name="n" * 1000)


def scope(count: int) -> Load:
    text = lines(count, lambda i: f"fn f{i}() {{}}") + "fn main() {  }\n"
    names = (*(f"f{i}" for i in range(count)), "main")
    return Load(
        f"{count:,}",
        {"u.ty": text},
        [],
        "u.ty",
        "fn main() { ",
        offers=names,
        kind=FUNCTION_ITEM,
        work="1 loads, 1 parses, not checked",
    )


def members(count: int) -> Load:
    """The value has them from a trait. For each field or method of its own the checker looks at
    all the others of the type, which takes longer than the rest."""
    text = f"trait Act {{\n{lines(count, lambda i: f'    fn m{i}(self);')}}}\nfn last<T: Act>(x: T) {{ x. }}\n"
    names = tuple(f"m{i}" for i in range(count))
    return Load(
        f"{count:,}",
        {"u.ty": text},
        [],
        "u.ty",
        "{ x.",
        offers=names,
        kind=METHOD_ITEM,
        work="1 loads, 1 parses, checked",
    )


def last_of(size: str, texts: dict[str, str], work: str, is_whole: bool) -> Load:
    """Asks for the only field of a value in the last function of `u.ty`."""
    text = texts["u.ty"] + "struct S { here: int }\nfn last(s: S) { s. }\n"
    return Load(
        size,
        texts | {"u.ty": text},
        [],
        "u.ty",
        "fn last(s: S) { s.",
        offers=("here",),
        kind=FIELD_ITEM,
        work=work,
        is_whole=is_whole,
    )


def long_file(count: int) -> Load:
    text = lines(count, lambda i: f"fn f{i}(a: int) -> int {{ let b = a + {i}; return b; }}")
    return last_of(f"{count:,}", {"u.ty": text}, "1 loads, 1 parses, checked", True)


def broken(count: int) -> Load:
    """What is wrong is taken out, and then the program is loaded once more."""
    bad = lines(count, lambda i: f"pub fn f{i}() {{ let = {i}; }}")
    texts = {"u.ty": f"import m;\n{bad}", "m.ty": f"import gone;\n{bad}"}
    return last_of(f"{count:,}", texts, "2 loads, 1 parses, checked", False)


def nested(deep: int, count: int) -> Load:
    """Each of them begins further right than the one before, and has its `}` in a line that begins
    further left, so everything up to the end of the last one is in it. It is looked at only once."""
    heads = lines(deep, lambda i: f"{' ' * i}fn f{i}x() {{\nlet = {i}; }}")
    last = f"{' ' * deep}fn g() {{\n{lines(count, lambda i: 'g();')}let = 1; }}\n"
    return last_of(f"{deep:,} with {count:,}", {"u.ty": heads + last}, "2 loads, 1 parses, checked", False)


def tuples(count: int) -> Load:
    """The type of the last one is too long to be written, so the server does not know it."""
    text = "fn main() {\n    let t0 = (1, 2);\n" + lines(count, lambda i: f"    let t{i + 1} = (t{i}, t{i});")
    before = f"\n    t{count}."
    return Load(
        f"{count:,}",
        {"u.ty": f"{text[:-1]}{before}\n}}\n"},
        [],
        "u.ty",
        before,
        is_whole=False,
        work="1 loads, 1 parses, checked",
    )


def brackets(count: int) -> Load:
    """More than the parser takes, so there is no tree and nothing to find."""
    before = f"fn last(s: int) {{ {'(' * count}s."
    return Load(f"{count:,}", {"u.ty": before}, [], "u.ty", before, is_whole=False, work="0 loads, 0 parses, not checked")


def prefix(count: int) -> Load:
    """One of the names goes with what is written."""
    long = "g" * (count + 1)
    text = lines(count, lambda i: f"fn f{i}() {{}}") + f"fn {long}() {{}}\nfn last() {{ {long[:-1]} }}\n"
    return Load(
        f"{count:,}",
        {"u.ty": text},
        [],
        "u.ty",
        "fn last() { ",
        word=long[:-1],
        typed=count,
        offers=(long,),
        kind=FUNCTION_ITEM,
        is_whole=False,
        work="1 loads, 1 parses, not checked",
    )


def directory_of(count: int) -> Load:
    names = tuple(f"m{i}" for i in range(count))
    return Load(
        f"{count:,}",
        {"u.ty": "import d.\nfn main() {}\n"} | {f"d/{name}.ty": "" for name in names},
        [],
        "u.ty",
        "import d.",
        offers=names,
        kind=MODULE_ITEM,
        work="0 loads, 0 parses, not checked",
    )


CASES = [
    Case("outline", Outline(), functions, (20_000,), (40_000,), (100_000,), TOO_LARGE),
    Case("outline_flat", Outline(is_flat=True), fields, (5_000,), (10_000,), (20_000,), TOO_LARGE),
    Case("refs_programs", References(), programs, (400,), (800,)),
    Case("refs_shared", References(), shared, (100,), (200,)),
    Case("refs_uses", References(), calls, (20_000,), (40_000,), (200_000,), TOO_MANY),
    Case("refs_long_uri", References(), deep, (6_000,), (12_000,), (20_000,), TOO_LARGE),
    Case("refs_meanings_m", References(), meanings, (1_000, 100), (2_000, 100)),
    Case("refs_meanings_k", References(), meanings, (1_000, 100), (1_000, 200)),
    Case("refs_meanings_both", References(), meanings, (1_000, 100), (2_000, 200), times=4),
    Case("refs_from_generic", References(), from_generic, (3_000,), (6_000,)),
    Case("refs_family", References(), family, (2_000,), (4_000,), (2_000, 198_000), TOO_MANY),
    Case("rename_sparse_p", Rename(), sparse, (40, 20), (80, 20)),
    Case("rename_sparse_f", Rename(), sparse, (20, 40), (20, 80)),
    Case("rename_diags", Rename(), mistakes, (5,), (10,)),
    Case("rename_impls", Rename(), implementations, (2_000,), (4_000,)),
    Case("rename_edits", Rename(), edits, (6_000,), (12_000,), (16_000,), TOO_LARGE),
    Case("complete_scope", Completion(), scope, (10_000,), (20_000,)),
    Case("complete_members", Completion(), members, (10_000,), (20_000,)),
    Case("complete_file", Completion(), long_file, (10_000,), (20_000,)),
    Case("complete_broken", Completion(), broken, (3_000,), (6_000,)),
    Case("complete_nested", Completion(), nested, (100, 40_000), (200, 80_000)),
    Case("complete_tuple", Completion(), tuples, (100,), (200,)),
    Case("complete_brackets", Completion(), brackets, (50_000,), (100_000,)),
    # With 10,000 names or files, the heap is still so small that each of them costs less. From 20,000
    # on, all of them cost the same.
    Case("complete_prefix", Completion(), prefix, (20_000,), (40_000,)),
    Case("complete_import", Completion(), directory_of, (20_000,), (40_000,)),
]


# ---- How it is measured ----


@dataclasses.dataclass(frozen=True)
class Taken:
    seconds: float
    memory: int
    # What the request keeps in the end.
    entries: int
    bytes: int
    # How many milliseconds it took to check everything before, and to look for the name.
    checked: int
    searched: int


def write(load: Load, directory: pathlib.Path) -> None:
    for name, text in load.texts.items():
        path = directory / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)


def start(client: Client, load: Load, directory: pathlib.Path, abilities: dict) -> None:
    """Opens what `load` asks about, and waits until all of it is checked."""
    params = {
        "rootUri": directory.as_uri(),
        "capabilities": abilities,
        "initializationOptions": {"entries": load.entries},
    }
    client.ask("initialize", params)
    for name in dict.fromkeys([load.document, *(name for name, _ in load.also)]):
        document = {"uri": (directory / name).as_uri(), "version": 1, "text": load.texts[name]}
        client.send(lsp_scale.message("textDocument/didOpen", {"textDocument": document}))
    client.settle((directory / load.document).as_uri())


@contextlib.contextmanager
def client_of(deadline: Deadline, typhoon: str, log: pathlib.Path) -> Iterator[Client]:
    """A client of a new server, which writes what it does to the file `log`."""
    with log.open("wb") as written:
        with deadline.process("env", "TYPHOON_LSP_LOG=debug", typhoon, "lsp", stderr=written) as child:
            yield Client(child, log)


def run(
    deadline: Deadline, typhoon: str, load: Load, question: Question, directory: pathlib.Path, asked: int = ASKED
) -> Taken:
    """Asks a new server about `load`, which was written to `directory`, `asked` times."""
    log = directory.with_suffix(".log")
    with client_of(deadline, typhoon, log) as client:
        start(client, load, directory, question.abilities())

        def ask(document: str, before: str) -> tuple[float, dict]:
            about = {"textDocument": {"uri": (directory / document).as_uri()}}
            position = load.position(document, before)
            position["character"] += load.typed
            params = about | {"position": position} | question.params(load)
            begin = time.monotonic()
            answer = client.ask(question.method, params)
            return time.monotonic() - begin, answer

        checked = sum(ms for kind, what, ms in client.log_lines() if kind == "checked" or what == "settle")
        kept, seconds = (0, 0), []
        for document, before in [(load.document, load.before)] * asked + list(load.also):
            known, said = len(client.steps()), len(client.log_lines())
            taken, answer = ask(document, before)
            if load.fails:
                check_failure(answer, load)
            else:
                question.check(answer, load, directory)
            if (document, before) == (load.document, load.before):
                seconds.append(taken)
            steps = client.steps()[known:]
            expected = question.kept(load, directory)
            if expected is not None:
                kept = check_kept(steps, expected)
            if load.work:
                check_work(client.log_lines()[said:], load.work)
        memory = lsp_scale.peak(client.child.pid)
        client.stop()
    searched = sum(ms for _, stage, _, _, ms in steps if stage == "Collect")
    return Taken(min(seconds), memory, *kept, checked, searched)


def check_kept(steps: list, expected: tuple[int, int]) -> tuple[int, int]:
    if not steps:
        raise Failure("the log says nothing about the request")
    kept = steps[-1][2:4]
    if kept != expected:
        raise Failure(f"the request keeps {kept[0]} things and {kept[1]} bytes, not {expected[0]} and {expected[1]}")
    return kept


def check_work(steps: list[tuple[str, str, int]], expected: str) -> None:
    """Whether all that the server did for a request was to find out what can be written, like this."""
    done = [what for _, what, _ in steps]
    if len(done) != 1 or not done[0].startswith(f"completion, {expected}, "):
        raise Failure(f"the log says {done}, not '{expected}'")


# ---- Everything at once ----


def crowd(count: int) -> Load:
    """So many programs that all take some time."""
    large = "pub fn call() {}\n" + lines(1_000, lambda i: f"pub fn f{i}(a: int) -> int {{ a + {i} }}")
    large += "struct S { field: int }\nfn last(s: S) { s.field; }\n"
    texts = {f"p{i}.ty": "import u;\nfn main() { u.call(); }\n" for i in range(count)}
    others = {"one.ty": "pub fn it() {}\n", "two.ty": "\npub fn it() {}\n", "z.ty": "import link;\nfn main() {}\n"}
    texts = {"u.ty": large} | others | texts
    entries = [name for name in texts if name[0] in "pz"]
    return Load(f"{count:,}", texts, entries, "u.ty", "pub fn ", "call", "other")


def crowded(deadline: Deadline, typhoon: str, load: Load, directory: pathlib.Path) -> Taken:
    """How long the longest step takes while there is always a rename and other requests, and
    changes on disk. Everybody gets one answer, and the right one, or is told that something has
    changed."""
    one, link, log = directory / "one.ty", directory / "link.ty", directory.with_suffix(".log")
    link.unlink(missing_ok=True)
    link.symlink_to("one.ty")
    at = {"textDocument": {"uri": (directory / load.document).as_uri()}}
    written = dataclasses.replace(
        load, before="fn last(s: S) { s.", word="field", offers=("field",), kind=FIELD_ITEM
    )
    there = at | {"position": load.position(load.document, written.before)}
    at |= {"position": load.position(load.document, load.before)}

    def told() -> None:
        one.write_text("pub fn it() {}\n# one\n")
        client.send(lsp_scale.message("workspace/didChangeWatchedFiles", {"changes": []}))

    def untold() -> None:
        one.write_text("pub fn it() {}\n# two\n")

    def led_elsewhere() -> None:
        link.unlink()
        link.symlink_to("two.ty")

    with client_of(deadline, typhoon, log) as client:
        start(client, load, directory, {})

        def send(method: str) -> int:
            params = there if method == COMPLETION else at | {"newName": load.new_name}
            client.send(client.request(method, params))
            return client.requests

        def renaming() -> int:
            return sum(kind == "rename" for kind, *_ in client.steps())

        def look_until(is_enough: Callable[[], bool], rename: int) -> None:
            """Asks for one outline after another, which have their answers at once, and for what
            can be written while the last request about that still waits, so that there is always
            one."""
            while client.answers[rename] is None and not is_enough():
                client.wait(*typed[-2:-1])
                typed.append(send(COMPLETION))
                client.wait(send(OUTLINE))

        renames, others, typed = [], [], []
        for change in (told, untold, led_elsewhere):
            known = renaming()
            rename = send(RENAME)
            others += [send(REFERENCES), send(HOVER)]
            # It begins after the uses that somebody has asked for before.
            look_until(lambda: renaming() >= known + 5, rename)
            change()
            look_until(lambda: False, rename)
            renames.append(client.answers[rename])
        client.wait(*others, *typed)
        # Nothing changes any more, so there has to be an answer.
        renames.append(client.ask(RENAME, at | {"newName": load.new_name}))
        for number, answer in enumerate(renames):
            if number == 0 and answer.get("error", {}).get("code") == CONTENT_MODIFIED:
                continue
            Rename().check(answer, load, directory)
        told_off = 0
        for number in typed:
            if client.answers[number].get("error", {}).get("code") == CONTENT_MODIFIED:
                told_off += 1
            else:
                Completion().check(client.answers[number], written, directory)
        # The server is told of one change, when two of them may wait.
        if told_off > 2:
            raise Failure(f"{told_off} of {len(typed)} requests were told that something has changed")
        memory = lsp_scale.peak(client.child.pid)
        client.stop()
        steps = client.log_lines()
    return longest(steps, len(renames), len(load.entries), memory)


def longest(steps: list[tuple[str, str, int]], renames: int, programs: int, memory: int) -> Taken:
    """The longest of these steps, which must be the longest check of a rename or the delivery of
    an answer. That one checks a program twice, and nothing else may keep a client waiting for
    longer than that. What can be written is found out in one step, however long that takes, but
    not all the time."""
    most = max((ms for _, what, ms in steps if re.match(r"\w+ (Recheck|Answer),", what)), default=0)
    in_a_row = 0
    for kind, what, ms in steps:
        is_quick = what.startswith("completion, ")
        in_a_row = in_a_row + 1 if is_quick else 0
        if in_a_row > IN_A_ROW:
            raise Failure(f"there are {in_a_row} answers about what can be written, and everybody else waits")
        if ms > most + SLACK_MS and not is_quick:
            raise Failure(f"'{kind} {what}' took {ms} ms, and the longest check of a rename {most} ms")
    begun = sum(what.startswith("rename Locate") for _, what, _ in steps)
    if begun < renames + 2:
        raise Failure(f"{renames} renames took {begun} attempts, though two changes were not told")
    # At most three attempts for each, and two steps for each program.
    did = sum(what.startswith("rename ") for _, what, _ in steps)
    if begun > 3 * renames or did > begun * (2 * programs + 5):
        raise Failure(f"{renames} renames took {begun} attempts and {did} steps with {programs} programs")
    return Taken(max(most, 1) / 1e3, memory, did, 0, 0, 0)


# ---- The table ----


def row(name: str, loads: tuple[Load, Load], taken: tuple[Taken, Taken]) -> tuple[str, float]:
    small, large = taken
    ratio = large.seconds / small.seconds
    line = (
        f"| {name} | {loads[0].size} | {loads[1].size} "
        f"| {small.seconds * 1e3:.1f} -> {large.seconds * 1e3:.1f} ms | {ratio:.2f} "
        f"| {small.entries:,} -> {large.entries:,} | {small.bytes:,} -> {large.bytes:,} "
        f"| {small.memory / MIB:.0f} -> {large.memory / MIB:.0f} MiB |"
    )
    return line, ratio


def middle(measure: Callable[[], Taken], runs: int) -> Taken:
    """The run whose time is in the middle."""
    return sorted((measure() for _ in range(runs)), key=lambda taken: taken.seconds)[runs // 2]


def measure(deadline: Deadline, typhoon: str, scratch: pathlib.Path, runs: int, limit: float) -> bool:
    """Prints a line for every case. Whether all of them are within the limit."""
    print("\n| case | small | large | time | ratio | things kept | bytes kept | peak |")
    print("|---|---|---|---|---|---|---|---|")
    within, notes = True, []
    for case in CASES:
        loads = (case.load(*case.small), case.load(*case.large))
        directories = [scratch / f"{case.name}{number}" for number in range(3)]
        for load, directory in zip(loads, directories):
            write(load, directory)
        small, large = (
            middle(lambda: run(deadline, typhoon, load, case.question, directory), runs)
            for load, directory in zip(loads, directories)
        )
        line, ratio = row(case.name, loads, (small, large))
        print(line, flush=True)
        # Four times the work may take five times as long.
        within &= ratio <= limit * case.times / 2
        if case.name.startswith("refs_meanings"):
            notes.append(
                f"{case.name}: the check before that took {small.checked} -> {large.checked} ms, "
                f"and the one that looks for the name {small.searched} -> {large.searched} ms"
            )
        if case.over:
            load = dataclasses.replace(case.load(*case.over), fails=case.why)
            write(load, directories[2])
            taken = run(deadline, typhoon, load, case.question, directories[2], 1)
            size = f"{taken.bytes:,} bytes kept, " if taken.entries else ""
            notes.append(f"{case.name}: {load.size} fail after {taken.seconds * 1e3:.0f} ms, {size}'{load.fails}'")
    loads = (crowd(10), crowd(20))
    taken = []
    for number, load in enumerate(loads):
        directory = scratch / f"mixed{number}"
        write(load, directory)
        taken.append(middle(lambda: crowded(deadline, typhoon, load, directory), runs))
    line, ratio = row("mixed", loads, tuple(taken))
    print(line, flush=True)
    print("", "For `mixed`, that is the longest step, and how many steps the renames took.", *notes, sep="\n")
    return within and ratio <= limit
