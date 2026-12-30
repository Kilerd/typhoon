"""A language server for lsp_scale_test.py that knows words, and nothing about what they mean.

    python3 lsp_fake.py [FAULT [REASON]]

That is enough for the texts of lsp_scale_nav.py, as long as they are small. With a `FAULT` it has
one mistake, and with a `REASON` it refuses what it is asked for that one.
"""

from __future__ import annotations

import json
import pathlib
import re
import sys
import urllib.parse

STRUCT = "struct "
COMPLETION = "textDocument/completion"
MODIFIED = {"code": -32801, "message": "something has changed"}


def read() -> dict | None:
    head = sys.stdin.buffer.readline()
    return json.loads(sys.stdin.buffer.read(int(head.split()[1]) + 2)) if head else None


def write(body: dict) -> None:
    data = json.dumps(body).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n%s" % (len(data), data))
    sys.stdout.buffer.flush()


def log(text: str) -> None:
    print(f"typhoon lsp: {text}", file=sys.stderr, flush=True)


def within(line: int, start: int, end: int) -> dict:
    return {"start": {"line": line, "character": start}, "end": {"line": line, "character": end}}


def outline(uri: str, text: str, has_trees: bool) -> list[dict]:
    if has_trees:
        found = re.finditer(r"^fn (\w+)\(\) \{\}$", text, re.MULTILINE)
        return [
            {
                "name": match[1],
                "detail": "()",
                "kind": 12,
                "range": within(line, 0, len(match[0])),
                "selectionRange": within(line, 3, match.end(1) - match.start()),
            }
            for line, match in enumerate(found)
        ]
    # A type, one line for each field, and a line with its end.
    name, count = text.split()[1], text.count(": int")
    whole = {"start": {"line": 0, "character": 0}, "end": {"line": count + 1, "character": 1}}
    symbols = [{"name": name, "kind": 5, "location": {"uri": uri, "range": whole}}]
    for i in range(count):
        location = {"uri": uri, "range": within(i + 1, 4, len(f"    f{i}: int"))}
        symbols.append({"name": f"f{i}", "kind": 8, "location": location, "containerName": name})
    return symbols


class Fake:
    def __init__(self, fault: str, reason: str) -> None:
        self.fault = fault
        self.reason = reason
        self.root = pathlib.Path()
        self.programs = 0
        self.has_trees = False
        # How often somebody has asked what can be written.
        self.offered = 0
        # The first rename among other things, until somebody tells about a change.
        self.late: int | None = None

    def initialize(self, params: dict) -> dict:
        self.root = pathlib.Path(urllib.parse.unquote(params["rootUri"].removeprefix("file://")))
        self.programs = max(1, len(params["initializationOptions"]["entries"]))
        documents = params["capabilities"].get("textDocument", {}).get("documentSymbol", {})
        self.has_trees = documents.get("hierarchicalDocumentSymbolSupport", False)
        return {}

    def uses(self, params: dict) -> tuple[str, dict[pathlib.Path, list[dict]], int]:
        """The word that is asked about, where it is, and how many things more there are to keep: one
        for each `impl` with it, and for each type but the first that has a field called so."""
        # A link is changed all the time, and may be missing for a moment.
        paths = [path for path in self.root.rglob("*.ty") if path.name != "link.ty"]
        texts = {path: path.read_text() for path in paths}
        asked = next(path for path in texts if path.as_uri() == params["textDocument"]["uri"])
        at = params["position"]
        line = texts[asked].split("\n")[at["line"]]
        word = re.match(r"\w+", line[at["character"] :])[0]
        is_field = line.startswith(STRUCT)
        found, links, types = {}, 0, 0
        for path, text in texts.items():
            for number, line in enumerate(text.split("\n")):
                # The fields of other types are called like this as well.
                if is_field and line.startswith(STRUCT) and (path, number) != (asked, at["line"]):
                    continue
                for match in re.finditer(rf"\b{word}\b", line):
                    found.setdefault(path, []).append(within(number, *match.span()))
                    links += line.startswith("impl ")
                    types += line.startswith(STRUCT)
        return word, found, links + max(0, types - 1)

    def offers(self, params: dict) -> dict:
        """The names that can be written at a place, and how that was found out."""
        path = next(path for path in self.root.rglob("*.ty") if path.as_uri() == params["textDocument"]["uri"])
        text, at = path.read_text(), params["position"]
        line = text.split("\n")[at["line"]]
        before, after = line[: at["character"]], line[at["character"] :]
        typed = re.search(r"\w*$", before)[0]
        start, before = len(before) - len(typed), before.removesuffix(typed)
        is_wrong = "let = " in text
        work = f"{1 + is_wrong} loads, 1 parses, checked"
        if before.startswith("import "):
            names, kind, work = [path.stem for path in (self.root / "d").iterdir()], 9, "0 loads, 0 parses, not checked"
        elif "(((" in before:
            names, kind, work = [], 0, "0 loads, 0 parses, not checked"
        elif not before.endswith("."):
            names, kind, work = re.findall(r"^fn (\w+)", text, re.MULTILINE), 3, "1 loads, 1 parses, not checked"
        elif "trait " in text:
            names, kind = re.findall(r"fn (\w+)\(self\)", text), 2
        else:
            names, kind = re.findall(r"^struct S { (\w+)", text, re.MULTILINE), 5
        where = within(at["line"], start, at["character"] + len(re.match(r"\w*", after)[0]))
        shown = [name for name in sorted(names) if len(names) <= 200 or name.startswith(typed)][:200]
        items = [
            {
                "label": name,
                "kind": kind,
                "detail": "something",
                "sortText": f"{number:04}",
                "textEdit": {"range": where, "newText": name},
            }
            for number, name in enumerate(shown)
        ]
        is_incomplete = len(names) > 200 or is_wrong or " = (t0, t0)" in text or "(((" in before
        if self.fault == "more work":
            work = "4 loads, 1 parses, checked"
        self.offered += 1
        if self.fault != "no log" and not (self.fault == "one log" and self.offered > 1):
            log(f"did completion, {work}, {len(names)} names, {'in' * is_incomplete}complete, 4 ms")
        return {"isIncomplete": is_incomplete, "items": items}

    def tell(self, kind: str, stage: str, entries: int, size: int) -> None:
        entries += self.fault == "things"
        size += self.fault == "bytes"
        if self.fault != "no log":
            log(f"did {kind} {stage}, {entries} entries, {size} bytes, 4 ms")

    def answer(self, method: str, params: dict) -> object:
        """The result of a request that something may be wrong with."""
        if method == "textDocument/documentSymbol":
            uri = params["textDocument"]["uri"]
            path = next(path for path in self.root.rglob("*.ty") if path.as_uri() == uri)
            return outline(uri, path.read_text(), self.has_trees)
        if method == COMPLETION:
            return self.offers(params)
        word, found, links = self.uses(params)
        entries = self.programs + len(found) + sum(map(len, found.values())) + links
        size = sum(len(str(path).encode()) for path in found)
        if method == "textDocument/references":
            self.tell("references", "Collect", entries, size)
            uris = {path.as_uri(): places for path, places in found.items()}
            return [{"uri": uri, "range": place} for uri in sorted(uris) for place in uris[uri]]
        new = params["newName"]
        entries += sum(map(len, found.values()))
        if not self.reason or self.fault == "with text":
            size += sum(len(re.sub(rf"\b{word}\b", new, path.read_text()).encode()) for path in found)
        # Something has changed, so it has begun once more.
        for _ in range(1 if self.fault == "undisturbed" else 5 if self.late is None else 2):
            self.tell("rename", "Locate", 1, 0)
        self.tell("rename", "Plan" if self.reason else "Recheck", entries, size)
        return {
            "changes": {
                path.as_uri(): [{"range": place, "newText": new} for place in places] for path, places in found.items()
            }
        }

    def spoil(self, result: object) -> object:
        """`result` with the mistake, if it is one of those."""
        if self.fault in ("null", "text"):
            return {"null": None, "text": "abc"}[self.fault]
        if isinstance(result, dict) and "items" in result:
            if self.fault == "whole":
                result["isIncomplete"] = not result["isIncomplete"]
            elif self.fault == "more" and not result["items"]:
                result["items"] = [{"label": "more"}]
            elif result["items"]:
                result["items"] = self.spoil(result["items"])
            return result
        if isinstance(result, dict):
            changes = result["changes"]
            uri = max(changes)
            if self.fault == "elsewhere":
                changes[uri + "x"] = changes.pop(uri)
            else:
                changes[uri] = self.spoil(changes[uri])
            return result
        last = result[-1]
        if self.fault == "left out":
            result.pop()
        elif self.fault == "more":
            result.append(last)
        elif self.fault == "moved":
            where = last.get("textEdit") or last.get("location", last)
            where["range"]["start"]["character"] += 1
        elif self.fault == "elsewhere":
            where = last.get("textEdit") or last.get("location", last)
            name = next(name for name in ("uri", "newText", "name") if name in where)
            where[name] += "x"
        return result

    def reply(self, number: int, method: str, params: dict) -> None:
        body = {"jsonrpc": "2.0", "id": number}
        if method == "initialize":
            write(body | {"result": self.initialize(params)})
            return
        # The last one is asked for before the others, and nobody looks at what it finds.
        if method in ("shutdown", "textDocument/hover") or (
            method == "textDocument/references" and params["position"] == {"line": 0, "character": 0}
        ):
            log("did settle, 3 ms")
            write(body | {"result": None})
            if method == "shutdown" and self.fault == "late":
                write(body | {"id": 1000})
            return
        result = self.answer(method, params)
        if self.late is None and method.endswith("/rename") and (self.root / "link.ty").is_symlink():
            self.late = number
            if self.fault != "undisturbed":
                return
        if self.fault == "slow":
            log("did settle, 500 ms")
        if self.fault == "silent":
            sys.exit(0)
        if self.fault == "changed":
            body["error"] = MODIFIED
        elif self.fault == "failed":
            body["error"] = {"code": -32803, "message": "no reason"}
        elif self.reason and self.fault != "anyway":
            body["error"] = {"code": -32803, "message": self.reason}
        else:
            body["result"] = self.spoil(result)
        write(body)
        if self.fault == "twice":
            write(body)
        if self.fault == "nobody":
            write(body | {"id": 1000})


    def notice(self, method: str) -> None:
        if method == "workspace/didChangeWatchedFiles" and self.late is not None:
            write({"jsonrpc": "2.0", "id": self.late, "error": MODIFIED})


def main() -> None:
    fault, reason, *_ = [*sys.argv[1:], "", ""]
    fake = Fake(fault, reason)
    while (told := read()) is not None:
        if "id" in told:
            fake.reply(told["id"], told["method"], told["params"])
        else:
            fake.notice(told["method"])


if __name__ == "__main__":
    main()
