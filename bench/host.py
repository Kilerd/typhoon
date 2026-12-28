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


def parse_cpu_model(cpuinfo):
    """The first `model name` in the lines of /proc/cpuinfo, or None without one."""
    for line in cpuinfo:
        name, colon, value = line.partition(":")
        if colon and name.strip() == "model name" and value.strip():
            return value.strip()
    return None


def cpu_model():
    """The name of the processor, or None where it cannot be told."""
    if platform.system() == "Darwin":
        try:
            proc = subprocess.run(
                ["sysctl", "-n", "machdep.cpu.brand_string"], capture_output=True, timeout=10)
        except (OSError, subprocess.TimeoutExpired):
            return None
        if proc.returncode != 0:
            return None
        return proc.stdout.decode("utf-8", "replace").strip() or None
    try:
        with open("/proc/cpuinfo", "r", encoding="utf-8", errors="replace") as handle:
            return parse_cpu_model(handle)
    except OSError:
        return None


def usable_cpus():
    """How many CPUs this process may run on: its affinity mask, not a cgroup quota.

    None where the system does not let the process ask. The number of CPUs of the
    machine would not be an answer then: the process may be limited to some of them.
    """
    if not hasattr(os, "sched_getaffinity"):
        return os.cpu_count()
    try:
        return len(os.sched_getaffinity(0))
    except OSError:
        return None


def machine_info():
    """Describe this machine, under the names the results have it by in the JSON."""
    return {
        "machine": platform.machine(),
        "platform": platform.platform(),
        "cpu_model": cpu_model(),
        "usable_cpus": usable_cpus(),
    }


def describe_machine(info):
    return "%s, %s CPUs usable, %s" % (
        info["cpu_model"] or "unknown CPU",
        info["usable_cpus"] or "unknown number of",
        info["platform"],
    )
