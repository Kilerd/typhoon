#!/usr/bin/env python3
"""Measure Typhoon compile times and verify static libgc linkage.

Compiles a fixed set of representative `.ty` programs at `-O0` and `-O2`
(1 warm-up build plus `--runs` timed builds, reporting the median) -- small
single-file programs and the multi-module prototype under
`examples/prototype/`, built from its entry file -- splits
each build into frontend+IR and clang+link via `TYPHOON_TIMINGS=json`,
optionally measures warm-cache `go build` on matching Go benchmarks, and
verifies via `ldd` / `otool -L` that produced binaries do not dynamically
link `libgc`.

Standard library only, so it runs on the python3 that ships with macOS.
"""

import argparse
import json
import os
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

BENCH_DIR = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.dirname(BENCH_DIR)

# (name, ty_relpath, go_relpath_or_none, budgets_ms_by_opt_level)
#
# A `main.ty` entry is a whole program: every module under its directory is
# compiled with it and counted in its lines.
CASES = [
    (
        "traits",
        os.path.join("examples", "traits.ty"),
        None,
        {0: 300.0, 2: 800.0},
    ),
    (
        "k_nucleotide",
        os.path.join("bench", "k_nucleotide", "main.ty"),
        os.path.join("bench", "k_nucleotide", "main.go"),
        {0: 500.0, 2: 1500.0},
    ),
    (
        "nbody",
        os.path.join("bench", "nbody", "main.ty"),
        os.path.join("bench", "nbody", "main.go"),
        {0: 500.0, 2: 1500.0},
    ),
    (
        "prototype",
        os.path.join("examples", "prototype", "main.ty"),
        None,
        {0: 500.0, 2: 1500.0},
    ),
]

GO_FALLBACKS = ["/opt/homebrew/opt/go/bin/go", "/usr/local/go/bin/go"]
TYPHOON_FALLBACKS = [
    os.path.join(REPO_ROOT, "target", "release", "typhoon"),
    os.path.join(REPO_ROOT, "target", "debug", "typhoon"),
]


def die(message):
    sys.stderr.write("error: %s\n" % message)
    sys.exit(2)


def find_go(explicit):
    if explicit:
        resolved = shutil.which(explicit)
        if resolved is None:
            die("--go %s is not an executable" % explicit)
        return resolved
    found = shutil.which("go")
    if found:
        return found
    for candidate in GO_FALLBACKS:
        if os.path.isfile(candidate) and os.access(candidate, os.X_OK):
            return candidate
    return None


def find_typhoon(explicit):
    if explicit:
        if not (os.path.isfile(explicit) and os.access(explicit, os.X_OK)):
            die("--typhoon %s is not an executable file" % explicit)
        return os.path.abspath(explicit)
    for candidate in TYPHOON_FALLBACKS:
        if os.path.isfile(candidate) and os.access(candidate, os.X_OK):
            return candidate
    return None


def parse_opt_levels(raw):
    levels = []
    for part in raw.split(","):
        text = part.strip()
        if not text:
            continue
        try:
            level = int(text)
        except ValueError:
            die("invalid optimisation level %r" % text)
        if level < 0 or level > 3:
            die("optimisation level %d out of range 0..=3" % level)
        if level not in levels:
            levels.append(level)
    if not levels:
        die("--opt-levels must specify at least one level")
    return levels


def program_lines(entry):
    """Line count of the program compiled from `entry`, all modules included."""
    if os.path.basename(entry) == "main.ty":
        sources = []
        for dirpath, _, files in os.walk(os.path.dirname(entry)):
            sources.extend(os.path.join(dirpath, f) for f in files if f.endswith(".ty"))
    else:
        sources = [entry]
    total = 0
    for source in sources:
        with open(source, "r", encoding="utf-8") as handle:
            total += len(handle.read().splitlines())
    return total


def parse_timing_json(stderr_text):
    for line in reversed(stderr_text.splitlines()):
        text = line.strip()
        if not text.startswith("{"):
            continue
        try:
            data = json.loads(text)
        except ValueError:
            continue
        if "frontend_ir_ms" in data and "clang_link_ms" in data:
            return data
    return None


def is_libgc_dep(line):
    """Return True if a dynamic dep line names Boehm GC (not libgcc_s)."""
    for token in line.split():
        base = os.path.basename(token).lower()
        if base.startswith("libgc.") or base.startswith("libgc-"):
            return True
    return False


def inspect_dynamic_libs(binary):
    """Return (tool_name, dynamic_lib_lines, libgc_lines) for a native binary."""
    system = platform.system()
    if system == "Linux":
        cmd = ["ldd", binary]
        skip = 0
    elif system == "Darwin":
        cmd = ["otool", "-L", binary]
        skip = 1
    else:
        return None, [], []

    proc = subprocess.run(cmd, capture_output=True)
    if proc.returncode != 0:
        err = proc.stderr.decode("utf-8", "replace").strip()
        die("%s failed on %s: %s" % (" ".join(cmd), binary, err))
    lines = [
        line.strip()
        for line in proc.stdout.decode("utf-8", "replace").splitlines()[skip:]
        if line.strip()
    ]
    gc_lines = [line for line in lines if is_libgc_dep(line)]
    return cmd[0], lines, gc_lines


def time_typhoon_build(typhoon, source_path, opt_level, runs):
    """Warm up once, then time `runs` builds and inspect libgc linkage."""
    env = os.environ.copy()
    env["TYPHOON_TIMINGS"] = "json"

    with tempfile.TemporaryDirectory(prefix="typhoon-ctime-") as tmpdir:
        out_bin = os.path.join(tmpdir, "out_bin")
        cmd = [typhoon, "build", "-O%d" % opt_level, source_path, "-o", out_bin]

        warm = subprocess.run(cmd, cwd=REPO_ROOT, env=env, capture_output=True)
        if warm.returncode != 0:
            sys.stderr.write("typhoon build failed for %s (-O%d):\n" % (source_path, opt_level))
            sys.stderr.write(warm.stderr.decode("utf-8", "replace"))
            return None

        wall_runs = []
        fe_runs = []
        clang_runs = []
        for _ in range(runs):
            if os.path.exists(out_bin):
                os.remove(out_bin)
            start = time.perf_counter()
            proc = subprocess.run(cmd, cwd=REPO_ROOT, env=env, capture_output=True)
            elapsed_ms = (time.perf_counter() - start) * 1000.0
            if proc.returncode != 0:
                sys.stderr.write("typhoon build failed for %s (-O%d):\n" % (source_path, opt_level))
                sys.stderr.write(proc.stderr.decode("utf-8", "replace"))
                return None
            wall_runs.append(elapsed_ms)
            timing = parse_timing_json(proc.stderr.decode("utf-8", "replace"))
            if timing is not None:
                fe_runs.append(float(timing["frontend_ir_ms"]))
                clang_runs.append(float(timing["clang_link_ms"]))

        tool, dynamic_libs, libgc_deps = inspect_dynamic_libs(out_bin)

    return {
        "wall_ms": statistics.median(wall_runs),
        "wall_runs_ms": wall_runs,
        "frontend_ir_ms": statistics.median(fe_runs) if fe_runs else None,
        "frontend_ir_runs_ms": fe_runs,
        "clang_link_ms": statistics.median(clang_runs) if clang_runs else None,
        "clang_link_runs_ms": clang_runs,
        "dep_tool": tool,
        "dynamic_libs": dynamic_libs,
        "libgc_deps": libgc_deps,
        "static_libgc": len(libgc_deps) == 0,
    }


def time_go_build(go, go_path, runs):
    """Warm up the Go build cache once, then time `runs` builds."""
    go_dir = os.path.dirname(go_path)
    go_file = "./" + os.path.basename(go_path)

    with tempfile.TemporaryDirectory(prefix="typhoon-go-ctime-") as tmpdir:
        out_bin = os.path.join(tmpdir, "go_bin")
        cmd = [go, "build", "-o", out_bin, go_file]

        warm = subprocess.run(cmd, cwd=go_dir, capture_output=True)
        if warm.returncode != 0:
            sys.stderr.write("go build failed for %s:\n" % go_path)
            sys.stderr.write(warm.stderr.decode("utf-8", "replace"))
            return None

        wall_runs = []
        for _ in range(runs):
            if os.path.exists(out_bin):
                os.remove(out_bin)
            start = time.perf_counter()
            proc = subprocess.run(cmd, cwd=go_dir, capture_output=True)
            elapsed_ms = (time.perf_counter() - start) * 1000.0
            if proc.returncode != 0:
                sys.stderr.write("go build failed for %s:\n" % go_path)
                sys.stderr.write(proc.stderr.decode("utf-8", "replace"))
                return None
            wall_runs.append(elapsed_ms)

    return {
        "wall_ms": statistics.median(wall_runs),
        "wall_runs_ms": wall_runs,
    }


def fmt_ms(value):
    if value is None:
        return "-"
    return "%.1f" % value


def main():
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument(
        "--typhoon",
        metavar="PATH",
        help="typhoon compiler to use (default: target/release/typhoon, then target/debug/typhoon)",
    )
    parser.add_argument("--go", metavar="PATH", help="go toolchain to use (default: $PATH)")
    parser.add_argument("--no-go", action="store_true", help="skip Go compile-time comparison")
    parser.add_argument(
        "--runs",
        type=int,
        default=5,
        help="timed builds per case after 1 warm-up build, median reported (default: 5)",
    )
    parser.add_argument(
        "--only",
        metavar="NAME",
        action="append",
        help="run only this case (repeatable)",
    )
    parser.add_argument(
        "--opt-levels",
        default="0,2",
        help="comma-separated optimisation levels to test (default: 0,2)",
    )
    parser.add_argument(
        "--tolerance",
        type=float,
        default=0.0,
        metavar="FRACTION",
        help="slack added to budgets before failing --check (default: 0.0)",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="exit non-zero if any median compile time exceeds its budget or libgc is dynamically linked",
    )
    parser.add_argument(
        "--json",
        metavar="FILE",
        help="write detailed JSON results to FILE (use '-' for stdout)",
    )
    args = parser.parse_args()

    if args.runs < 1:
        die("--runs must be at least 1")

    opt_levels = parse_opt_levels(args.opt_levels)

    selected = CASES
    if args.only:
        known = {entry[0] for entry in CASES}
        for name in args.only:
            if name not in known:
                die(
                    "unknown case %r (have: %s)"
                    % (name, ", ".join(entry[0] for entry in CASES))
                )
        selected = [entry for entry in CASES if entry[0] in args.only]

    typhoon = find_typhoon(args.typhoon)
    if typhoon is None:
        die(
            "no typhoon compiler found; build with `cargo build --release -p typhoon -p typhoon-runtime` "
            "or pass --typhoon PATH"
        )

    go = None
    go_version = None
    if not args.no_go:
        go = find_go(args.go)
        if go is not None:
            go_version = (
                subprocess.run([go, "version"], capture_output=True)
                .stdout.decode("utf-8", "replace")
                .strip()
            )

    quiet_stdout = args.json == "-"
    out = sys.stderr if quiet_stdout else sys.stdout

    out.write("machine    : %s %s\n" % (platform.machine(), platform.platform()))
    out.write("typhoon    : %s\n" % typhoon)
    if go is not None:
        out.write("go         : %s (%s)\n" % (go_version, go))
    else:
        out.write("go         : skipped\n")
    out.write("runs       : %d (+1 warm-up, median reported)\n" % args.runs)
    out.write("opt levels : %s\n\n" % ", ".join("-O%d" % lvl for lvl in opt_levels))

    results = []
    failures = []

    for name, ty_rel, go_rel, budgets in selected:
        ty_path = os.path.join(REPO_ROOT, ty_rel)
        if not os.path.isfile(ty_path):
            die("missing source file: %s" % ty_path)
        lines = program_lines(ty_path)

        go_result = None
        if go is not None and go_rel is not None:
            go_path = os.path.join(REPO_ROOT, go_rel)
            if os.path.isfile(go_path):
                go_result = time_go_build(go, go_path, args.runs)
                if go_result is None:
                    failures.append("%s: go build failed" % name)

        for opt in opt_levels:
            measured = time_typhoon_build(typhoon, ty_path, opt, args.runs)
            if measured is None:
                failures.append("%s (-O%d): typhoon build failed" % (name, opt))
                continue

            budget_ms = budgets.get(opt)
            limit_ms = (
                budget_ms * (1.0 + args.tolerance) if budget_ms is not None else None
            )
            within_budget = limit_ms is None or measured["wall_ms"] <= limit_ms
            passed = within_budget and measured["static_libgc"]

            if not measured["static_libgc"]:
                failures.append(
                    "%s (-O%d): binary dynamically links libgc (%s)"
                    % (name, opt, ", ".join(measured["libgc_deps"]))
                )
            elif not within_budget:
                failures.append(
                    "%s (-O%d): median %.1fms exceeds budget %.1fms"
                    % (name, opt, measured["wall_ms"], limit_ms)
                )

            row = {
                "case": name,
                "source": ty_rel,
                "lines": lines,
                "opt_level": opt,
                "frontend_ir_ms": measured["frontend_ir_ms"],
                "clang_link_ms": measured["clang_link_ms"],
                "total_ms": measured["wall_ms"],
                "go_build_ms": go_result["wall_ms"] if go_result else None,
                "budget_ms": budget_ms,
                "static_libgc": measured["static_libgc"],
                "dep_tool": measured["dep_tool"],
                "dynamic_libs": measured["dynamic_libs"],
                "libgc_deps": measured["libgc_deps"],
                "pass": passed,
                "runs": {
                    "wall_ms": measured["wall_runs_ms"],
                    "frontend_ir_ms": measured["frontend_ir_runs_ms"],
                    "clang_link_ms": measured["clang_link_runs_ms"],
                    "go_build_ms": go_result["wall_runs_ms"] if go_result else None,
                },
            }
            results.append(row)

    out.write(
        "| case | lines | opt | frontend+IR (ms) | clang+link (ms) | total (ms) "
        "| go build (ms) | budget (ms) | libgc | result |\n"
    )
    out.write("|---|---:|---|---:|---:|---:|---:|---:|---|---|\n")
    for row in results:
        budget_str = "<= %.0f" % row["budget_ms"] if row["budget_ms"] is not None else "-"
        gc_str = "static" if row["static_libgc"] else "DYNAMIC"
        res_str = "PASS" if row["pass"] else "FAIL"
        out.write(
            "| %s | %d | -O%d | %s | %s | %s | %s | %s | %s | %s |\n"
            % (
                row["case"],
                row["lines"],
                row["opt_level"],
                fmt_ms(row["frontend_ir_ms"]),
                fmt_ms(row["clang_link_ms"]),
                fmt_ms(row["total_ms"]),
                fmt_ms(row["go_build_ms"]),
                budget_str,
                gc_str,
                res_str,
            )
        )

    payload = {
        "machine": platform.machine(),
        "platform": platform.platform(),
        "typhoon": typhoon,
        "go": go,
        "go_version": go_version,
        "runs": args.runs,
        "opt_levels": opt_levels,
        "tolerance": args.tolerance,
        "timestamp": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "results": results,
        "failures": failures,
    }

    if args.json:
        serialized = json.dumps(payload, indent=2, sort_keys=True) + "\n"
        if args.json == "-":
            sys.stdout.write(serialized)
        else:
            with open(args.json, "w", encoding="utf-8") as handle:
                handle.write(serialized)
            out.write("\nwrote %s\n" % args.json)

    if failures:
        out.write("\n")
        for failure in failures:
            out.write("FAIL: %s\n" % failure)
        if args.check:
            return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
