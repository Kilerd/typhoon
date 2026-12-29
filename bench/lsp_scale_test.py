#!/usr/bin/env python3
"""Tests of lsp_scale.py: `python3 lsp_scale_test.py`. Standard library only.

They are about compilers and servers that hang or lie, and need no real one.
"""

import json
import os
import pathlib
import tempfile
import time
import unittest

import lsp_scale
from lsp_scale import Deadline, Failure


class WithScripts(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        # A word that is in every diagnostic may be in a path as well.
        self.directory = pathlib.Path(scratch.name).resolve() / "severity"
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
        self.waits = f"exec 3> '{path}'\necho started >&3\nsleep 20 &\nwait"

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

    def labels(self, found, uri, sent):
        """What comes of it when a program has `found` so many diagnostics for each of two
        roots, and says that it has sent so many for `uri`."""
        params = {"uri": uri, "diagnostics": [{"severity": 1, "message": "severity"}] * sent}
        text = json.dumps({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": params})
        (self.directory / "sent").write_text(text + "\n")
        program = self.script("labels", f"echo 5000000 {found} {found}\ncat '{self.directory}/sent'\ncat")
        return lsp_scale.labels(Deadline(10), program, 3, self.directory)[0]

    def test_labels_are_counted(self):
        uri = (self.directory / "u.ty").as_uri()
        self.assertEqual(self.labels(3, uri, 3), 0.005)
        for found, about, sent, why in [
            (2, uri, 3, "diagnostics, not"),
            (3, uri, 2, "2 diagnostics were sent"),
            (3, uri, 4, "4 diagnostics were sent"),
            (3, uri.replace("u.ty", "a.ty"), 3, "a.ty, not 3"),
        ]:
            with self.assertRaisesRegex(Failure, why):
                self.labels(found, about, sent)

    def test_only_diagnostics_are(self):
        for message in [b"", b"no JSON", b"[]", b"{}", b'{"params":{"uri":"a"}}', b'{"params":{"diagnostics":[]}}']:
            with self.assertRaisesRegex(Failure, "not about any diagnostics"):
                lsp_scale.check_sent(message, "a", 0)


if __name__ == "__main__":
    unittest.main()
