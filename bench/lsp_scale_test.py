#!/usr/bin/env python3
"""Tests of lsp_scale.py: `python3 lsp_scale_test.py`. Standard library only.

They are about compilers and servers that hang or lie, and need no real one.
"""

import concurrent.futures
import dataclasses
import json
import os
import pathlib
import shlex
import sys
import tempfile
import time
import unittest

import lsp_scale
import lsp_scale_nav
from lsp_scale import Deadline, Failure


class WithScripts(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        # A word that is in every diagnostic may be in a path as well, and so may a quote.
        self.directory = pathlib.Path(scratch.name).resolve() / "o'neil $HOME severity"
        self.directory.mkdir()

    def script(self, name, text):
        path = self.directory / name
        path.write_text(f"#!/bin/sh\n{text}\n")
        path.chmod(0o755)
        return path


class Hanging(WithScripts):
    def setUp(self):
        super().setUp()
        # Whoever is still there has this open for writing.
        path = self.directory / "fifo"
        os.mkfifo(path)
        self.alive = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
        self.addCleanup(os.close, self.alive)
        self.start = time.monotonic()
        self.waits = f"exec 3> {shlex.quote(str(path))}\necho started >&3\nsleep 20 &\nwait"

    def assert_nobody_left(self):
        """That everything has ended long before it would by itself."""
        self.assertEqual(os.read(self.alive, 100), b"started\n")
        while time.monotonic() < self.start + 10:
            try:
                self.assertEqual(os.read(self.alive, 100), b"")
                return
            except BlockingIOError:
                time.sleep(0.01)
        self.fail("a process that the script has started runs on")

    def test_a_build_ends_with_everything_that_it_has_started(self):
        typhoon = self.script("typhoon", self.waits)
        with self.assertRaisesRegex(Failure, "no result after 2 seconds"):
            lsp_scale.build(Deadline(2), typhoon, self.directory)
        self.assert_nobody_left()

    def test_so_does_a_server(self):
        typhoon = self.script("typhoon", self.waits)
        with self.assertRaisesRegex(Failure, "no result after 2 seconds"):
            lsp_scale.serve(Deadline(2), typhoon, b"")
        self.assert_nobody_left()

    def test_half_an_answer_is_none(self):
        typhoon = self.script("typhoon", f"printf 'Content-Length: 9\\r\\n\\r\\n{{'\n{self.waits}")
        with self.assertRaisesRegex(Failure, "no result after 2 seconds"):
            lsp_scale.serve(Deadline(2), typhoon, b"")
        self.assert_nobody_left()


class Lying(WithScripts):
    def test_a_build_that_fails(self):
        with self.assertRaisesRegex(Failure, "exit code 3"):
            lsp_scale.build(Deadline(10), self.script("typhoon", "exit 3"), self.directory)

    def labels(self, found, last):
        """What comes of it when a program has `found` so many diagnostics for each of two
        roots, and `last` is its last message."""
        sent = self.directory / "sent"
        sent.write_text(last + "\n")
        program = self.script("labels", f"echo 5000000 {found} {found}\ncat {shlex.quote(str(sent))}\ncat")
        return lsp_scale.labels(Deadline(10), program, 3, self.directory)[0]

    def told(self, uri, diagnostics, method="textDocument/publishDiagnostics"):
        return json.dumps({"jsonrpc": "2.0", "method": method, "params": {"uri": uri, "diagnostics": diagnostics}})

    def test_labels_are_counted(self):
        uri, other = ((self.directory / name).as_uri() for name in ("u.ty", "a.ty"))
        item = {"severity": 1, "message": "severity"}
        self.assertEqual(self.labels(3, self.told(uri, [item] * 3)), 0.005)
        for found, last, why in [
            (2, self.told(uri, [item] * 3), "2, 2. diagnostics, not"),
            (3, self.told(uri, [item] * 2), "2 diagnostics were sent"),
            (3, self.told(uri, [item] * 4), "4 diagnostics were sent"),
            (3, self.told(other, [item] * 3), "a.ty, not 3 for"),
            (3, self.told(uri, [item] * 3, "$/other"), "not about any"),
            (3, self.told(uri, "abc"), "not about any"),
            (3, self.told(uri, [item, item, {"message": ["severity"]}]), "not about any"),
            (3, "", "no message"),
            (3, "[1", "no message"),
        ]:
            with self.subTest(last), self.assertRaisesRegex(Failure, why):
                self.labels(found, last)

    def test_names_are_counted(self):
        for found, is_right in [("6 3 3 6", True), ("0 3 3 6", False), ("6 2 3 6", False), ("6 3 0 6", False)]:
            program = self.script("names", f"echo 5000000 {found}\ncat")
            with self.subTest(found):
                if is_right:
                    self.assertEqual(lsp_scale.names(Deadline(10), program, 3)[0], 0.005)
                else:
                    with self.assertRaisesRegex(Failure, "`names` is wrong"):
                        lsp_scale.names(Deadline(10), program, 3)

    def test_every_program_has_seen_what_is_below(self):
        directory, last = self.directory / "programs", "m" * 100 + "0002"
        there, gone = f"import it with `import pkg.{last}`", f"no file `pkg/{last}.ty` exists either"

        def told(number, name, *hint):
            return say(number, [f"cannot find value `{name}`", *(f"module `pkg` has no item\n{text}" for text in hint)])

        def say(number, messages):
            return self.told((directory / f"p{number}.ty").as_uri(), [{"message": text} for text in messages])

        def reopen(first, second, after):
            """What comes of it when these are the messages about two programs at first, and
            about the second one in the end. The rest is as it should be."""
            changes = [told(0, f"in_{version}", there) for version in range(2, 7)]
            said = ['{"id": 1}', first, second, *changes, told(0, "in_7", gone), after, '{"id": 2}']
            (self.directory / "said").write_bytes(b"".join(lsp_scale.frame(text.encode()) for text in said))
            typhoon = self.script("typhoon", f"cat {shlex.quote(str(self.directory / 'said'))}\ncat")
            lsp_scale.reopen(Deadline(10), typhoon, directory, 2, 3)

        right = [told(0, "before", there), told(1, "before", there), told(1, "before", gone)]
        reopen(*right)
        for at, wrong in [
            # `pkg` is not imported, or the last module is missing in the list.
            (0, told(0, "before")),
            (0, told(0, "before", gone)),
            (1, told(1, "before")),
            (1, told(1, "before", gone)),
            # The right words are there, but the message is no text.
            (0, say(0, [{"text": "wrong", "debug": "`before`"}, there])),
            (1, say(1, ["`before`", [there]])),
            (2, say(1, [["`before`"], {"text": gone}])),
            # It is still in the list when there is no such file any more.
            (2, told(1, "before", there)),
            (2, told(0, "in_7", gone)),
        ]:
            with self.subTest(at=at, wrong=wrong), self.assertRaisesRegex(Failure, "expected .* not|about any"):
                reopen(*right[:at], wrong, *right[at + 1 :])

    def test_what_was_checked_before_the_documents_were_open_is_no_answer(self):
        directory = self.directory / "programs"
        names = [*(f"p{i}.ty" for i in range(lsp_scale.HANDED)), "last.ty"]

        def handed(said):
            """What comes of it when the server says this and then no more."""
            (self.directory / "said").write_bytes(b"".join(lsp_scale.frame(text.encode()) for text in said))
            typhoon = self.script("typhoon", f"cat {shlex.quote(str(self.directory / 'said'))}\nexec > /dev/null\ncat")
            return lsp_scale.handed(Deadline(10), typhoon, directory, 1, 1)

        def told(name, missing):
            item = {"message": f"cannot find value `{missing}`"}
            return self.told((directory / name).as_uri(), [item])

        def place(number, module, name):
            start, end = ({"line": 0, "character": at} for at in (7, 7 + len(name)))
            result = {"uri": (directory / module).as_uri(), "range": {"start": start, "end": end}}
            return json.dumps({"id": number, "result": result})

        with self.assertRaisesRegex(Failure, "closed its output"):
            handed([])
        # The files are there now, and each of them says what is missing.
        on_disk = [told(name, (directory / name).read_text().split()[-2].strip(";")) for name in names]
        is_open = [*(told(name, f"before{i}") for i, name in enumerate(names[:-1])), told("last.ty", "before")]
        shown = {"contents": {"kind": "markdown", "value": "```typhoon\nx: str\n```"}}
        # From here on everything is as it should be.
        rest = [place(2, "u0.ty", "same"), json.dumps({"id": 3, "result": shown}), place(4, "large.ty", "f0")]
        rest.append('{"id": 5}')
        handed(['{"id": 1}', *on_disk, *is_open, *rest])
        for left_out in [is_open, is_open[:1], is_open[-1:]]:
            said = on_disk + [text for text in is_open if text not in left_out]
            # It is still waiting for the others when the first answer comes.
            with self.subTest(left_out), self.assertRaisesRegex(Failure, "not about any diagnostics: {'id': 2,"):
                handed(['{"id": 1}', *said, *rest])

    def test_what_is_left_out_is_counted(self):
        def sent(said):
            return json.loads(self.told("a", [{"message": message} for message in said]))

        def about(names, left_out):
            said = [f"cannot find module or item `{name}`" for name in names]
            return sent(said + ([f"{left_out} more diagnostics in this file are not shown"] if left_out else []))

        names = lsp_scale.modules(1000)
        lsp_scale.check_missing(about(names[:199], 801), "a", names)
        lsp_scale.check_missing(about(lsp_scale.modules(2000)[:199], 1801), "a", lsp_scale.modules(2000))
        lsp_scale.check_missing(about(names[:200], 0), "a", names[:200])
        for told, count, why in [
            # As if only the first 200 of them had been looked for.
            (about(names[:200], 0), 1000, "`x.v199`.*, not '801 more"),
            (about(names[:199], 1), 1000, "the last diagnostic is '1 more .*, not '801 more"),
            (about(names[:199], 801), 2000, "the last diagnostic is '801 more .*, not '1801 more"),
            (about(names[:199], 802), 1000, "not '801 more"),
            (about(names[:198], 802), 1000, "199 diagnostics were sent for a, not 200"),
            (about(names[:200], 801), 1000, "201 diagnostics were sent for a, not 200"),
            (about(names[:199], 1), 200, "not about the missing module `x.v199`"),
            (about(names[1:200], 801), 1000, "not about the missing module `x.v0`"),
            (about(names[:1] * 199, 801), 1000, "not about the missing module `x.v1`"),
            (sent(["cannot read `x.v0`"]), 1, "not about the missing module `x.v0`"),
            (sent([None]), 1, "not about any diagnostics"),
        ]:
            with self.subTest(why), self.assertRaisesRegex(Failure, why):
                lsp_scale.check_missing(told, "a", lsp_scale.modules(count))

    def test_a_place_is_the_right_one(self):
        def at(line, character=7, uri="a", end=10, last=None):
            start, end = {"line": line, "character": character}, {"line": last or line, "character": end}
            return {"id": 1, "result": {"uri": uri, "range": {"start": start, "end": end}}}

        lsp_scale.check_place(at(3), "a", 3, "f12")
        wrong = [at(2), at(3, 6), at(3, uri="b"), at(3, end=7), at(3, end=9), at(3, end=11), at(3, last=4)]
        wrong += [{"id": 1, "result": result} for result in (None, [], {"uri": "a"}, [at(3)["result"]])]
        for answer in [*wrong, {"id": 1, "error": {"code": -32602}}]:
            with self.subTest(answer), self.assertRaisesRegex(Failure, "is not `f12` in line 3 of a"):
                lsp_scale.check_place(answer, "a", 3, "f12")

    def test_the_quickest_does_not_hide_the_memory_of_the_others(self):
        def quickest(samples):
            left = iter(samples)
            return lsp_scale.quickest(lambda: next(left), len(samples))

        small = quickest([(0.3, 20), (0.1, 20), (0.2, 20), (0.2, 20), (0.2, 20)])
        large = quickest([(0.6, 80), (0.4, 80), (0.2, 40), (0.4, 80), (0.4, 80)])
        self.assertEqual((small, large), ((0.1, 20), (0.2, 80)))
        self.assertEqual(quickest([(0.2, 90), (0.1, 30), (0.3, 10)]), (0.1, 30))

    def test_what_is_shown_is_the_right_name(self):
        def shown(text):
            return {"id": 1, "result": {"contents": {"kind": "markdown", "value": text}}}

        lsp_scale.check_shown(shown("```typhoon\nx: str\n```\nin `u.same<str>`"), "x: str")
        wrong = [shown("```typhoon\nx: int\n```"), shown("```typhoon\nx: str | None\n```"), shown("x: str"), shown(1)]
        for answer in [*wrong, {"id": 1, "result": None}, {"id": 1, "result": {"contents": "x: str"}}, {"id": 1}]:
            with self.subTest(answer), self.assertRaisesRegex(Failure, "does not show `x: str`"):
                lsp_scale.check_shown(answer, "x: str")

    def test_only_diagnostics_are(self):
        item = {"severity": 1, "message": "here"}
        lsp_scale.check_sent(json.loads(self.told("a", [item] * 3)), "a", 3)
        lsp_scale.check_sent(json.loads(self.told("a", [])), "a", 0)
        for told in [
            [],
            {},
            None,
            {"params": {"uri": "a", "diagnostics": [item] * 3}},
            json.loads(self.told("a", [item] * 3, "$/other")),
            json.loads(self.told("a", "abc")),
            json.loads(self.told("a", {"x": 1, "y": 2, "z": 3})),
            json.loads(self.told("a", {})),
            json.loads(self.told("a", [1, 2, 3])),
            json.loads(self.told("a", [{"severity": 1}] * 3)),
            json.loads(self.told("a", [{"message": {"text": "here"}}] * 3)),
            json.loads(self.told("a", None)),
            json.loads(self.told(None, [item] * 3)),
            {"method": "textDocument/publishDiagnostics", "params": [item] * 3},
            {"method": "textDocument/publishDiagnostics"},
        ]:
            with self.subTest(told), self.assertRaisesRegex(Failure, "not about any diagnostics"):
                lsp_scale.check_sent(told, "a", 3)


# The cases of lsp_scale_nav.py, as small as they can be.
SMALL = {
    "outline": (3,),
    "outline_flat": (3,),
    "refs_programs": (2,),
    "refs_shared": (2,),
    "refs_uses": (4,),
    "refs_long_uri": (4,),
    "refs_meanings_m": (3, 2),
    "refs_meanings_k": (2, 3),
    "refs_meanings_both": (3, 3),
    "refs_from_generic": (3,),
    "refs_family": (20, 40),
    "rename_sparse_p": (3, 2),
    "rename_sparse_f": (2, 3),
    "rename_diags": (2,),
    "rename_impls": (3,),
    "rename_edits": (4,),
    "complete_scope": (3,),
    "complete_members": (201,),
    "complete_file": (3,),
    "complete_broken": (3,),
    "complete_nested": (3, 2),
    "complete_tuple": (3,),
    "complete_brackets": (3,),
    "complete_prefix": (201,),
    "complete_import": (3,),
}

# What may be wrong with an answer that there should be, and with one that should be an error.
WRONG = ["left out", "more", "moved", "elsewhere", "null", "text", "failed", "changed"]
NOT_REFUSED = ["anyway", "failed", "changed"]
# With any of them, and with what the log says.
ALWAYS = ["twice", "nobody", "late", "silent"]
MISCOUNTED = ["things", "bytes", "no log"]
# With the names that can be written somewhere, and with what the log says about them.
NOT_WRITTEN = ["whole", "more work", "no log", "one log"]


def faults_of(question, load, directory):
    """What may be wrong with the answer to `question`."""
    if load.fails:
        found = [*NOT_REFUSED]
    elif question.method == lsp_scale_nav.COMPLETION:
        # Without any name there is none that can be wrong.
        wrong = [fault for fault in WRONG if load.offers or fault not in ("left out", "moved", "elsewhere")]
        found = [*wrong, *NOT_WRITTEN]
    else:
        found = [*WRONG]
    if question.kept(load, directory):
        found += MISCOUNTED
    if load.fails and question.method == lsp_scale_nav.RENAME:
        found.append("with text")
    return ["", *found, *ALWAYS]


class Asking(WithScripts):
    """`lsp_fake.py` gives every answer. One mistake must be enough to make a case fail."""

    def fake(self, *args):
        """A server with this fault, and with this reason to refuse."""
        command = [sys.executable, pathlib.Path(__file__).with_name("lsp_fake.py"), *args]
        return self.script("-".join(["typhoon", *args]).replace(" ", "-"), f"exec {shlex.join(map(str, command))}")

    def assert_found(self, what, tries):
        """That each of `tries`, by its name, fails if and only if it has one."""

        def outcome(measure):
            try:
                measure()
            except Failure as failure:
                return str(failure)
            return ""

        # Most of the time is that of processes which begin.
        with concurrent.futures.ThreadPoolExecutor(8) as pool:
            told = dict(zip(tries, pool.map(outcome, tries.values())))
        for name, failure in told.items():
            with self.subTest(what, name=name):
                if name:
                    self.assertNotIn(failure, ["", "there is no result after 20 seconds"])
                else:
                    self.assertEqual(failure, "")

    def test_every_case_has_a_small_one(self):
        self.assertEqual([case.name for case in lsp_scale_nav.CASES], [*SMALL])

    def test_a_mistake_is_found_in_every_case(self):
        for case in lsp_scale_nav.CASES:
            for why in dict.fromkeys(["", case.why]):
                load = dataclasses.replace(case.load(*SMALL[case.name]), fails=why)

                def tried(fault):
                    directory = self.directory / f"{case.name}-{fault}-{bool(why)}"
                    lsp_scale_nav.write(load, directory)
                    typhoon = self.fake(fault, why)
                    # Whether something is said about the second request is only seen if there is one.
                    asked = 2 if fault == "one log" else 1
                    return lambda: lsp_scale_nav.run(Deadline(20), typhoon, load, case.question, directory, asked)

                faults = faults_of(case.question, load, self.directory)
                self.assert_found(f"{case.name} {why}", {fault: tried(fault) for fault in faults})

    def test_mistakes_are_found_while_other_things_happen(self):
        load = lsp_scale_nav.crowd(2)

        def tried(fault):
            directory = self.directory / f"mixed-{fault}"
            lsp_scale_nav.write(load, directory)
            typhoon = self.fake(fault)
            return lambda: lsp_scale_nav.crowded(Deadline(20), typhoon, load, directory)

        faults = ["left out", "moved", "elsewhere", "whole", "null", "failed", "changed", *ALWAYS, "slow", "undisturbed"]
        self.assert_found("mixed", {fault: tried(fault) for fault in ["", *faults]})

    def test_no_step_is_longer_than_the_check_of_a_rename(self):
        def longest(*steps):
            return lsp_scale_nav.longest(list(steps), 1, 2, 7)

        checks = [("did", "rename Recheck, 3 entries, 9 bytes", ms) for ms in (40, 60, 50)]
        others = [("checked", "u.ty", 60 + lsp_scale_nav.SLACK_MS), ("did", "settle", 60)]
        begin = [("did", "rename Locate, 3 entries, 9 bytes", 1)] * 3
        self.assertEqual(longest(*begin, *checks, *others), lsp_scale_nav.Taken(0.06, 7, 6, 0, 0, 0))
        # However long it takes to find out what can be written, but the others have their turns.
        quick = [("did", "completion, 1 loads, 1 parses, checked, 1 names, complete", 900)] * lsp_scale_nav.IN_A_ROW
        self.assertEqual(longest(*begin, *quick, *checks, *quick), lsp_scale_nav.Taken(0.06, 7, 6, 0, 0, 0))
        late = ("did", "references Collect, 3 entries, 9 bytes", 61 + lsp_scale_nav.SLACK_MS)
        for steps in [
            [*begin, *checks, late],
            [*begin, *quick, quick[0], *checks],
            [*begin, late],
            [*begin, *checks * 9],
            [*begin, *begin[1:], *checks],
            [*begin[1:], *checks],
        ]:
            with self.subTest(steps), self.assertRaises(Failure):
                longest(*steps)

    def test_edits_are_applied(self):
        def edit(line, start, end, text):
            return {"range": lsp_scale_nav.spot(line, start, end - start), "newText": text}

        def over(first, last, text):
            start, end = ({"line": line, "character": character} for line, character in [first, last])
            return {"range": {"start": start, "end": end}, "newText": text}

        for text, edits, after in [
            ("ab\ncd\n", [edit(1, 0, 1, "x"), edit(0, 1, 2, "")], "a\nxd\n"),
            ("ab\ncd", [edit(0, 0, 1, "x"), edit(0, 1, 2, "y"), edit(1, 2, 2, "z")], "xy\ncdz"),
            # However a line ends, and with characters of two units.
            ("a\r\nb\rc\nd", [edit(1, 0, 1, "x"), edit(2, 0, 1, "y"), edit(3, 0, 1, "z")], "a\r\nx\ry\nz"),
            ("é😀b😀c", [edit(0, 3, 4, "x"), edit(0, 6, 7, "y")], "é😀x😀y"),
            ("ab\ncd\n", [over((0, 1), (1, 1), "-")], "a-d\n"),
        ]:
            with self.subTest(text):
                self.assertEqual(lsp_scale_nav.applied(text, edits), after)
        for why, edits in [
            ("two edits", [edit(0, 0, 2, "x"), edit(0, 1, 2, "y")]),
            ("two edits", [edit(0, 0, 1, "x"), edit(0, 0, 1, "x")]),
            ("two edits", [edit(0, 0, 0, "x"), edit(0, 0, 1, "y")]),
            ("two edits", [over((0, 1), (1, 2), "x"), edit(1, 0, 2, "y")]),
            ("ends before", [edit(0, 2, 1, "x")]),
            ("ends before", [over((1, 0), (0, 1), "x")]),
            # Places that a client would take for others: of the next line, or of the whole character.
            ("after the end", [edit(0, 1, 3, "x")]),
            ("after the end", [edit(0, 3, 4, "x")]),
            ("after the end", [edit(2, 0, 1, "x")]),
            ("in the middle", [edit(1, 1, 2, "x")]),
            ("in the middle", [edit(1, 0, 1, "x")]),
            ("no place", [edit(9, 0, 1, "x")]),
            ("no place", [edit(0, -1, 1, "x")]),
            ("no place", [edit(-1, 0, 1, "x")]),
            ("no edits", [{}]),
            ("whole numbers", [edit(0, 0.5, 1, "x")]),
            ("whole numbers", [over((0, 0), (0, 1.0), "x")]),
            ("whole numbers", [over((False, 0), (0, 1), "x")]),
            ("whole numbers", [over((0, False), (0, 1), "x")]),
            ("whole numbers", [over((0, 0), (False, 1), "x")]),
            ("whole numbers", [over((0, 0), (0, True), "x")]),
            ("whole numbers", [over((0, None), (0, 1), "x")]),
            ("whole numbers", [over((0, 0), ("0", 1), "x")]),
            ("no edits", [edit(0, 0, 1, None)]),
            ("no edits", "abc"),
            ("no edits", [None]),
            ("no edits", None),
        ]:
            with self.subTest(edits), self.assertRaisesRegex(Failure, why):
                lsp_scale_nav.applied("ab\n😀\n", edits)


if __name__ == "__main__":
    unittest.main()
