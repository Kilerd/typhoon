#!/usr/bin/env python3
"""Smoke-test the website image built from the Dockerfile (stdlib only).

    docker build --build-arg GIT_SHA="$(git rev-parse HEAD)" -t typhoon-site .
    python3 .github/scripts/check_site_image.py typhoon-site --git-sha "$(git rev-parse HEAD)"

It runs the image the way production does (read-only root file system, no
capabilities) and fails unless:

  1. the image is at most 40 MB (decimal, as `docker images` counts);
  2. `/healthz` answers 200 within 1 s of the container starting;
  3. the routes answer as site/server.ty documents them: `/api/version` names
     the commit, `/api/examples` lists the index fields, an example has its
     source, a static file and the `.wasm` have their types, another method
     gets a 405 with `Allow`, and an unknown path a 404;
  4. a request's access-log line is in `docker logs` within 1 s;
  5. `docker stop` returns within 2 s and the container exits with status 0.
"""

from __future__ import annotations

import argparse
import http.client
import json
import subprocess
import sys
import time
import uuid

MAX_IMAGE_BYTES = 40_000_000
READY_WITHIN_S = 1.0
LOG_WITHIN_S = 1.0
STOP_WITHIN_S = 2.0


def docker(*args: str) -> str:
    done = subprocess.run(["docker", *args], capture_output=True, text=True, check=True)
    return done.stdout.strip()


def request(port: int, method: str, path: str) -> tuple[int, dict[str, str], bytes]:
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=2)
    try:
        conn.request(method, path)
        resp = conn.getresponse()
        return resp.status, {k.lower(): v for k, v in resp.getheaders()}, resp.read()
    finally:
        conn.close()


def wait_ready(port: int, started: float) -> float:
    """Seconds from `started` until `/healthz` answers 200."""
    while time.monotonic() - started < READY_WITHIN_S + 4:
        try:
            if request(port, "GET", "/healthz")[0] == 200:
                return time.monotonic() - started
        except OSError:
            pass
        time.sleep(0.01)
    raise SystemExit("/healthz never answered 200")


def expect(failures: list[str], ok: bool, what: str) -> None:
    print(f"  {'ok ' if ok else 'FAIL'} {what}")
    if not ok:
        failures.append(what)


def check_routes(port: int, git_sha: str, failures: list[str]) -> None:
    status, headers, body = request(port, "GET", "/api/version")
    version = json.loads(body) if status == 200 else {}
    expect(failures, version.get("git_sha") == git_sha, f"/api/version names {git_sha}: {body!r}")

    status, headers, body = request(port, "GET", "/api/examples")
    index = json.loads(body) if status == 200 else []
    fields = {"name", "file", "milestone", "description"}
    expect(
        failures,
        len(index) > 0 and all(set(e) == fields for e in index),
        f"/api/examples lists {len(index)} examples with {sorted(fields)}",
    )

    status, headers, body = request(port, "GET", "/api/examples/fib")
    detail = json.loads(body) if status == 200 else {}
    expect(failures, "fn fib(" in detail.get("source", ""), "/api/examples/fib has its source")

    for path, content_type in [("/", "text/html"), ("/pkg/typhoon_rt.wasm", "application/wasm")]:
        status, headers, body = request(port, "GET", path)
        got = headers.get("content-type", "")
        expect(failures, status == 200 and got.startswith(content_type), f"GET {path}: {status} {got}")

    status, headers, _ = request(port, "POST", "/healthz")
    expect(failures, status == 405 and headers.get("allow") == "GET, HEAD", f"POST /healthz: {status} {headers}")

    status, _, _ = request(port, "GET", "/no-such-file")
    expect(failures, status == 404, f"GET /no-such-file: {status}")


def check_log(container: str, port: int, failures: list[str]) -> None:
    path = f"/log-probe-{uuid.uuid4().hex}"
    request(port, "GET", path)
    sent = time.monotonic()
    want = f"GET {path} 404 "
    while time.monotonic() - sent < LOG_WITHIN_S:
        logs = subprocess.run(["docker", "logs", container], capture_output=True, text=True).stderr
        if want in logs:
            expect(failures, True, f"access log line in docker logs after {time.monotonic() - sent:.3f}s")
            return
        time.sleep(0.02)
    expect(failures, False, f"access log line {want!r} in docker logs within {LOG_WITHIN_S}s")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("image")
    parser.add_argument("--git-sha", required=True, help="the GIT_SHA the image was built with")
    args = parser.parse_args()
    failures: list[str] = []

    size = int(docker("image", "inspect", args.image, "--format", "{{.Size}}"))
    expect(failures, size <= MAX_IMAGE_BYTES, f"image is {size:,} bytes (limit {MAX_IMAGE_BYTES:,})")

    container = f"typhoon-site-check-{uuid.uuid4().hex[:8]}"
    docker(
        "create", "--name", container, "--read-only", "--cap-drop", "ALL",
        "--security-opt", "no-new-privileges", "-p", "127.0.0.1::8080", args.image,
    )
    try:
        docker("start", container)
        started = time.monotonic()
        port = int(docker("port", container, "8080/tcp").splitlines()[0].rsplit(":", 1)[1])
        ready = wait_ready(port, started)
        expect(failures, ready <= READY_WITHIN_S, f"/healthz 200 after {ready:.3f}s (limit {READY_WITHIN_S}s)")

        check_routes(port, args.git_sha, failures)
        check_log(container, port, failures)

        stop_started = time.monotonic()
        docker("stop", "--time", "10", container)
        stopped = time.monotonic() - stop_started
        expect(failures, stopped <= STOP_WITHIN_S, f"docker stop took {stopped:.3f}s (limit {STOP_WITHIN_S}s)")
        code = docker("inspect", container, "--format", "{{.State.ExitCode}}")
        expect(failures, code == "0", f"exit status {code}")
    finally:
        print("--- docker logs (stderr) ---")
        print(subprocess.run(["docker", "logs", container], capture_output=True, text=True).stderr, end="")
        subprocess.run(["docker", "rm", "--force", container], capture_output=True)

    if failures:
        print(f"{len(failures)} check(s) failed", file=sys.stderr)
        return 1
    print("all checks passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
