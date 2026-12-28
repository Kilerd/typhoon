#!/usr/bin/env python3
"""Tests of host.py: `python3 host_test.py`. Standard library only."""

import errno
import os
import subprocess
import unittest
from unittest import mock

import host


def finished(returncode, stdout):
    return subprocess.CompletedProcess(["command"], returncode, stdout, b"")


class ParseCpuModel(unittest.TestCase):
    def test_takes_the_first_model_name(self):
        lines = ["processor\t: 0\n", "model name\t: AMD EPYC 9005: Turin \n", "model name\t: other\n"]
        self.assertEqual(host.parse_cpu_model(lines), "AMD EPYC 9005: Turin")

    def test_skips_lines_that_only_look_like_one(self):
        lines = ["model name\n", "model name\t:\n", "model name suffix\t: x\n", "model\t\t: 26\n", "\n"]
        self.assertIsNone(host.parse_cpu_model(lines))
        self.assertEqual(host.parse_cpu_model(lines + ["model name\t: y\n"]), "y")


class CpuModel(unittest.TestCase):
    def test_macos_needs_sysctl_to_succeed(self):
        answers = [
            (finished(0, b"Apple M4\n"), "Apple M4"),
            (finished(0, b"\n"), None),
            (finished(1, b"half an answer\n"), None),
            (FileNotFoundError(), None),
            (subprocess.TimeoutExpired("sysctl", 10), None),
        ]
        with mock.patch("host.platform.system", return_value="Darwin"):
            for answer, expected in answers:
                with mock.patch("host.subprocess.run", side_effect=[answer]):
                    self.assertEqual(host.cpu_model(), expected)

    def test_linux_without_cpuinfo(self):
        with mock.patch("host.platform.system", return_value="Linux"):
            with mock.patch("builtins.open", side_effect=PermissionError()):
                self.assertIsNone(host.cpu_model())


class UsableCpus(unittest.TestCase):
    def test_counts_the_affinity_mask(self):
        with mock.patch.object(os, "sched_getaffinity", create=True, return_value={3, 5}):
            self.assertEqual(host.usable_cpus(), 2)

    def test_is_unknown_when_the_mask_is_refused(self):
        for code in (errno.EPERM, errno.ENOSYS):
            refused = OSError(code, os.strerror(code))
            with mock.patch.object(os, "sched_getaffinity", create=True, side_effect=refused):
                self.assertIsNone(host.usable_cpus())


class Describe(unittest.TestCase):
    def test_machine(self):
        info = {"machine": "x86_64", "platform": "Linux-7", "cpu_model": "EPYC", "usable_cpus": 32}
        self.assertEqual(host.describe_machine(info), "EPYC, 32 CPUs usable, Linux-7")
        info.update(cpu_model=None, usable_cpus=None)
        self.assertEqual(
            host.describe_machine(info), "unknown CPU, unknown number of CPUs usable, Linux-7")

    def test_a_compiler_that_is_not_there(self):
        path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "no-such-compiler")
        identity = host.typhoon_identity(path)
        self.assertEqual(identity, (None, None))
        self.assertEqual(
            host.describe_typhoon(path, identity), path + " (unknown version, sha256 unknown)")


if __name__ == "__main__":
    unittest.main()
