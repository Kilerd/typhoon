"""What a benchmark result needs to be read later: the compiler and the machine.

Shared by run.py and compile_time.py. Standard library only.
"""

import hashlib
import os
import platform
import subprocess


def typhoon_identity(path):
    """Return (version, sha256) of the compiler at `path`; either may be None.

    The hash tells two compilers of the same version apart, such as the one a
    bootstrap has just built and an older one still lying in `target/`.
    """
    version = None
    try:
        proc = subprocess.run([path, "--version"], capture_output=True, timeout=60)
        if proc.returncode == 0:
            version = proc.stdout.decode("utf-8", "replace").strip() or None
    except (OSError, subprocess.TimeoutExpired):
        pass
    try:
        with open(path, "rb") as handle:
            digest = hashlib.sha256(handle.read()).hexdigest()
    except OSError:
        digest = None
    return version, digest


def describe_typhoon(path, identity):
    version, digest = identity
    return "%s (%s, sha256 %s)" % (path, version or "unknown version", (digest or "unknown")[:12])


def cpu_model():
    """The name of the processor, or None where it cannot be told."""
    if platform.system() == "Darwin":
        try:
            proc = subprocess.run(
                ["sysctl", "-n", "machdep.cpu.brand_string"], capture_output=True, timeout=10)
        except (OSError, subprocess.TimeoutExpired):
            return None
        return proc.stdout.decode("utf-8", "replace").strip() or None
    try:
        with open("/proc/cpuinfo", "r", encoding="utf-8", errors="replace") as handle:
            for line in handle:
                if line.startswith("model name"):
                    return line.split(":", 1)[1].strip() or None
    except OSError:
        pass
    return None


def usable_cpus():
    """How many CPUs this process may run on: its affinity mask, not a cgroup quota."""
    if hasattr(os, "sched_getaffinity"):
        return len(os.sched_getaffinity(0))
    return os.cpu_count()


def describe_machine():
    return "%s, %s CPUs usable, %s" % (
        cpu_model() or "unknown CPU", usable_cpus() or "?", platform.platform())
