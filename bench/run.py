#!/usr/bin/env python3
"""Run the typhoon benchmark suite against the Go baselines.

For every benchmark directory it builds `main.go` (always) and `main.ty`
(only if a typhoon compiler is available), warms each binary up once, then
runs `--runs` interleaved rounds (alternating which binary goes first in each
round so transient machine load hits both equally), takes the median wall-clock
time and prints a Markdown table of the typhoon/Go ratio against the targets
in DESIGN section 2.

Standard library only, so it runs on the python3 that ships with macOS.
"""

import argparse
import hashlib
import json
import os
import platform
import shutil
import statistics
import subprocess
import sys
import time

BENCH_DIR = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.dirname(BENCH_DIR)

# Cap inline stdout captured into --json output so large benchmarks like fasta
# do not bloat result files; full byte-for-byte comparison still runs in memory.
OUTPUT_JSON_LIMIT = 4096

# name, target ratio (typhoon / go), the DESIGN section 2 row it comes from.
BENCHMARKS = [
    ("fib", 1.0, "pure CPU + recursion, M1"),
    ("loops", 1.0, "pure CPU + recursion, M1"),
    ("mandelbrot", 1.0, "float, M1"),
    ("nbody", 1.0, "float, M1"),
    ("binary_trees", 2.0, "allocation heavy, M2 (Boehm phase)"),
    ("fannkuch", 1.0, "integer arrays, M2"),
    ("spectral_norm", 1.0, "float, M1 target, needs list<float> from M2"),
    ("k_nucleotide", 1.5, "dict heavy, M3 (M4: 1.0x)"),
    ("fasta", 1.0, "strings and buffered output, M4"),
]

GO_FALLBACKS = ["/opt/homebrew/opt/go/bin/go", "/usr/local/go/bin/go"]
TYPHOON_FALLBACKS = [
    os.path.join(REPO_ROOT, "target", "release", "typhoon"),
    os.path.join(REPO_ROOT, "target", "debug", "typhoon"),
]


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
        # The benchmarks are built from inside their own directory, so a
        # relative path would not resolve there.
        return os.path.abspath(explicit)
    for candidate in TYPHOON_FALLBACKS:
        if os.path.isfile(candidate) and os.access(candidate, os.X_OK):
            return candidate
    return None


def die(message):
    sys.stderr.write("error: %s\n" % message)
    sys.exit(2)


def build(cmd, cwd, what):
    proc = subprocess.run(cmd, cwd=cwd, capture_output=True)
    if proc.returncode != 0:
        sys.stderr.write("\n%s build failed in %s\n" % (what, cwd))
        sys.stderr.write("  $ %s\n" % " ".join(cmd))
        sys.stderr.write(proc.stdout.decode("utf-8", "replace"))
        sys.stderr.write(proc.stderr.decode("utf-8", "replace"))
        return False
    return True


def run_once(binary, cwd):
    """Run `binary` once and return (elapsed_seconds, stdout_bytes), or (None, None)."""
    start = time.perf_counter()
    proc = subprocess.run([binary], cwd=cwd, capture_output=True)
    elapsed = time.perf_counter() - start
    if proc.returncode != 0:
        sys.stderr.write("\n%s exited with %d\n" % (binary, proc.returncode))
        sys.stderr.write(proc.stderr.decode("utf-8", "replace"))
        return None, None
    return elapsed, proc.stdout


def time_single(binary, cwd, runs):
    """Warm up once, then time `runs` runs of a single binary. Returns (times, stdout_bytes)."""
    _, output = run_once(binary, cwd)
    if output is None:
        return None, None
    times = []
    for _ in range(runs):
        elapsed, out = run_once(binary, cwd)
        if elapsed is None:
            return None, None
        if out != output:
            sys.stderr.write("\n%s is not deterministic across runs\n" % binary)
            return None, None
        times.append(elapsed)
    return times, output


def time_interleaved(go_bin, ty_bin, cwd, runs):
    """Warm up both binaries once, then interleave `runs` timed rounds.

    Even rounds run Go then Typhoon; odd rounds run Typhoon then Go.
    Returns (go_times, go_out, ty_times, ty_out, failed_side).
    """
    _, go_out = run_once(go_bin, cwd)
    if go_out is None:
        return None, None, None, None, "go"
    _, ty_out = run_once(ty_bin, cwd)
    if ty_out is None:
        return None, go_out, None, None, "typhoon"

    go_times = []
    ty_times = []
    for round_idx in range(runs):
        if round_idx % 2 == 0:
            order = (("go", go_bin, go_out, go_times), ("typhoon", ty_bin, ty_out, ty_times))
        else:
            order = (("typhoon", ty_bin, ty_out, ty_times), ("go", go_bin, go_out, go_times))

        for side, binary, expected, bucket in order:
            elapsed, out = run_once(binary, cwd)
            if elapsed is None:
                return go_times or None, go_out, ty_times or None, ty_out, side
            if out != expected:
                sys.stderr.write("\n%s is not deterministic across runs\n" % binary)
                return go_times or None, go_out, ty_times or None, ty_out, side
            bucket.append(elapsed)

    return go_times, go_out, ty_times, ty_out, None


def fmt_spread(times):
    return "%.3f-%.3f" % (min(times), max(times))


def serialize_output(raw_bytes):
    if len(raw_bytes) <= OUTPUT_JSON_LIMIT:
        return raw_bytes.decode("utf-8", "replace")
    digest = hashlib.sha256(raw_bytes).hexdigest()
    return "<%d bytes, sha256=%s>" % (len(raw_bytes), digest)


def show(label, text):
    lines = text.decode("utf-8", "replace").splitlines() or [""]
    limit = 20
    for line in lines[:limit]:
        sys.stdout.write("      %-8s | %s\n" % (label, line))
    if len(lines) > limit:
        sys.stdout.write("      %-8s | ... (%d more lines, %d bytes total)\n"
                         % (label, len(lines) - limit, len(text)))


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--only", metavar="NAME", action="append",
                        help="run only this benchmark (repeatable)")
    parser.add_argument("--runs", type=int, default=5,
                        help="timed runs per binary, median is reported (default: 5)")
    parser.add_argument("--typhoon", metavar="PATH",
                        help="typhoon compiler to use (default: target/release/typhoon, "
                             "then target/debug/typhoon)")
    parser.add_argument("--go", metavar="PATH", help="go toolchain to use (default: $PATH)")
    parser.add_argument("--no-typhoon", action="store_true",
                        help="only build and time the Go baselines, even if a typhoon "
                             "compiler is available")
    parser.add_argument("--tolerance", type=float, default=0.0, metavar="FRACTION",
                        help="slack added to every target before deciding PASS/FAIL, e.g. "
                             "0.05 to allow 1.05x against a 1.0x target (default: 0.0). "
                             "Timing noise on a laptop is a few percent even for identical "
                             "binaries.")
    parser.add_argument("--json", metavar="FILE", help="dump the results as JSON")
    args = parser.parse_args()

    if args.runs < 1:
        die("--runs must be at least 1")

    selected = BENCHMARKS
    if args.only:
        known = set(entry[0] for entry in BENCHMARKS)
        for name in args.only:
            if name not in known:
                die("unknown benchmark %r (have: %s)"
                    % (name, ", ".join(entry[0] for entry in BENCHMARKS)))
        selected = [entry for entry in BENCHMARKS if entry[0] in args.only]

    go = find_go(args.go)
    if go is None:
        die("no go toolchain found; pass --go PATH")
    go_version = subprocess.run([go, "version"], capture_output=True).stdout.decode().strip()
    pinned = ""
    version_file = os.path.join(BENCH_DIR, "GO_VERSION")
    if os.path.isfile(version_file):
        pinned = open(version_file).read().strip()

    if args.no_typhoon:
        if args.typhoon:
            die("--typhoon and --no-typhoon are mutually exclusive")
        typhoon = None
    else:
        typhoon = find_typhoon(args.typhoon)

    print("machine  : %s %s" % (platform.machine(), platform.platform()))
    print("go       : %s (%s)" % (go_version, go))
    if pinned and pinned not in go_version.split():
        print("           NOTE: bench/GO_VERSION pins %s, this is a different toolchain" % pinned)
    if typhoon is None:
        if args.no_typhoon:
            print("typhoon  : skipped (--no-typhoon), building and timing the Go baselines only.")
        else:
            print("typhoon  : NOT FOUND -- building and timing the Go baselines only.")
            print("           Build the compiler (cargo build --release) or pass --typhoon PATH")
            print("           to get the comparison table.")
        print("runs     : %d (+1 warm-up, median reported)" % args.runs)
    else:
        print("typhoon  : %s" % typhoon)
        print("runs     : %d (+1 warm-up, interleaved, alternating order, median reported)" % args.runs)
    print("")

    results = []
    failures = []

    for name, target, note in selected:
        directory = os.path.join(BENCH_DIR, name)
        print("== %s" % name)
        row = {"name": name, "target": target, "note": note}

        if not build([go, "build", "-o", "go_bin", "./main.go"], directory, "go"):
            failures.append("%s: go build failed" % name)
            continue

        go_bin = os.path.join(directory, "go_bin")
        ty_bin = None
        if typhoon is not None:
            if build([typhoon, "build", "-O2", "main.ty", "-o", "ty_bin"], directory, "typhoon"):
                ty_bin = os.path.join(directory, "ty_bin")
            else:
                failures.append("%s: typhoon build failed" % name)

        if ty_bin is not None:
            go_times, go_out, ty_times, ty_out, failed_side = time_interleaved(
                go_bin, ty_bin, directory, args.runs
            )
            if failed_side == "go":
                failures.append("%s: go binary failed" % name)
                continue
            if failed_side == "typhoon":
                failures.append("%s: typhoon binary failed" % name)
                # Still record Go baseline if it was not fully timed yet.
                if go_times is None or len(go_times) < args.runs:
                    go_times, go_out = time_single(go_bin, directory, args.runs)
                    if go_times is None:
                        failures.append("%s: go binary failed" % name)
                        continue
                row["go_median"] = statistics.median(go_times)
                row["go_min"] = min(go_times)
                row["go_max"] = max(go_times)
                row["go_times"] = go_times
                row["go_output"] = serialize_output(go_out)
                row["go_output_bytes"] = len(go_out)
                print("   go      : %.3fs (%s)" % (row["go_median"], fmt_spread(go_times)))
                results.append(row)
                continue

            row["interleaved"] = True
            row["go_median"] = statistics.median(go_times)
            row["go_min"] = min(go_times)
            row["go_max"] = max(go_times)
            row["go_times"] = go_times
            row["go_output"] = serialize_output(go_out)
            row["go_output_bytes"] = len(go_out)
            print("   go      : %.3fs (%s)" % (row["go_median"], fmt_spread(go_times)))

            row["ty_median"] = statistics.median(ty_times)
            row["ty_min"] = min(ty_times)
            row["ty_max"] = max(ty_times)
            row["ty_times"] = ty_times
            row["ty_output"] = serialize_output(ty_out)
            row["ty_output_bytes"] = len(ty_out)
            print("   typhoon : %.3fs (%s)" % (row["ty_median"], fmt_spread(ty_times)))

            row["output_match"] = go_out == ty_out
            if not row["output_match"]:
                print("")
                print("   !!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!")
                print("   !! OUTPUT MISMATCH in %s: the two implementations do not" % name)
                print("   !! agree, so the timing ratio below is meaningless.")
                print("   !!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!")
                show("go", go_out)
                show("typhoon", ty_out)
                print("")
                failures.append("%s: stdout mismatch between go and typhoon" % name)

            row["ratio"] = row["ty_median"] / row["go_median"] if row["go_median"] else float("inf")
            limit = target * (1.0 + args.tolerance)
            row["pass"] = row["output_match"] and row["ratio"] <= limit
            if not row["pass"] and row["output_match"]:
                failures.append("%s: ratio %.2fx exceeds target %.1fx (limit %.2fx)"
                                % (name, row["ratio"], target, limit))
        else:
            go_times, go_out = time_single(go_bin, directory, args.runs)
            if go_times is None:
                failures.append("%s: go binary failed" % name)
                continue
            row["interleaved"] = False
            row["go_median"] = statistics.median(go_times)
            row["go_min"] = min(go_times)
            row["go_max"] = max(go_times)
            row["go_times"] = go_times
            row["go_output"] = serialize_output(go_out)
            row["go_output_bytes"] = len(go_out)
            print("   go      : %.3fs (%s)" % (row["go_median"], fmt_spread(go_times)))

        results.append(row)

    print("")
    header = "| benchmark | go (s) | typhoon (s) | spread go / ty (s) | ratio ty/go | target | result |"
    print(header)
    print("|---|---|---|---|---|---|---|")
    for row in results:
        go_spread = fmt_spread(row["go_times"])
        if "ty_median" in row and "ratio" in row:
            ty_spread = fmt_spread(row["ty_times"])
            print("| %s | %.3f | %.3f | %s / %s | %.2fx | <= %.1fx | %s |"
                  % (row["name"], row["go_median"], row["ty_median"],
                     go_spread, ty_spread, row["ratio"],
                     row["target"], "PASS" if row["pass"] else "FAIL"))
        else:
            what = "baseline only" if typhoon is None else "typhoon FAILED"
            print("| %s | %.3f | - | %s / - | - | <= %.1fx | %s |"
                  % (row["name"], row["go_median"], go_spread, row["target"], what))
    print("")
    print("Targets are the DESIGN section 2 exit criteria for the milestone each row "
          "belongs to%s."
          % (", plus a %.0f%% tolerance" % (args.tolerance * 100) if args.tolerance else ""))
    print("M1 rows and fannkuch are <= 1.0x Go; binary_trees is <= 2.0x while the Boehm")
    print("collector is in place (M2), tightening to <= 1.0x after escape analysis (M5).")
    print("k_nucleotide is <= 1.5x at M3, tightening to <= 1.0x with the M4 string work;")
    print("fasta is <= 1.0x (M4).")
    if typhoon is None:
        print("typhoon was not run, so nothing here can pass or fail yet.")

    if args.json:
        payload = {
            "machine": platform.machine(),
            "platform": platform.platform(),
            "go_version": go_version,
            "go_version_pinned": pinned,
            "typhoon": typhoon,
            "runs": args.runs,
            "interleaved": typhoon is not None,
            "tolerance": args.tolerance,
            "timestamp": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
            "results": results,
        }
        with open(args.json, "w") as handle:
            json.dump(payload, handle, indent=2, sort_keys=True)
            handle.write("\n")
        print("wrote %s" % args.json)

    if failures:
        print("")
        for failure in failures:
            print("FAIL: %s" % failure)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
