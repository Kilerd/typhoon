#!/usr/bin/env python3
"""Smoke-test the website image built from the Dockerfile (stdlib only).

    docker build --build-arg GIT_SHA="$(git rev-parse HEAD)" -t typhoon-site .
    python3 .github/scripts/check_site_image.py typhoon-site --git-sha "$(git rev-parse HEAD)"

It runs the image the way production does (read-only root file system, no
capabilities) and fails unless:

  1. the image's files, unpacked, add up to at most 40 MB (decimal). They are
     counted from `docker export`, because under the containerd image store
     (which GitHub's runners use) `docker image inspect` reports the
     compressed size; that number is printed for comparison only;
  2. `/healthz` answers 200 within 1 s of `docker start`;
  3. the routes answer as site/server.ty documents them: `/api/version` names
     the commit, `/api/examples` lists the index fields, an example has its
     source, a static file and the `.wasm` have their types, another method
     gets a 405 with `Allow`, a request with a body a 413 without the server
     waiting for the body, and an unknown path a 404;
  4. a request's access-log line is in `docker logs` within 1 s;
  5. `docker stop` returns within 2 s and the container exits with status 0.
"""

from __future__ import annotations

import argparse
import http.client
import json
import subprocess
import sys
import tarfile
import time
import uuid

MAX_UNPACKED_BYTES = 40_000_000
READY_WITHIN_S = 1.0
LOG_WITHIN_S = 1.0
STOP_WITHIN_S = 2.0
# A 413 is decided from the request head alone. A server that waited for the
# body instead would answer only when its 10 s request timeout ran out.
REFUSE_WITHIN_S = 1.0


def docker(*args: str) -> str:
    done = subprocess.run(["docker", *args], capture_output=True, text=True)
    if done.returncode != 0:
        raise SystemExit(f"docker {' '.join(args)} exited with {done.returncode}: {done.stderr.strip()}")
    return done.stdout.strip()


def unpacked_size(container: str) -> int:
    """Bytes of the files in the container, summed over the tar stream that
    `docker export` writes; nothing is unpacked to disk."""
    with subprocess.Popen(["docker", "export", container], stdout=subprocess.PIPE) as proc:
        try:
            with tarfile.open(fileobj=proc.stdout, mode="r|") as tar:
                total = sum(member.size for member in tar)
        except tarfile.TarError as err:
            proc.kill()
            raise SystemExit(f"docker export {container}: {err}") from err
        # The zero blocks that pad the archive out after its last member.
        proc.stdout.read()
    if proc.returncode != 0:
        raise SystemExit(f"docker export {container} exited with {proc.returncode}")
    return total


def request(
    port: int, method: str, path: str, headers: dict[str, str] | None = None
) -> tuple[int, dict[str, str], bytes]:
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=2)
    try:
        conn.request(method, path, headers=headers or {})
        resp = conn.getresponse()
        return resp.status, {k.lower(): v for k, v in resp.getheaders()}, resp.read()
    finally:
        conn.close()


def json_body(status: int, body: bytes) -> object:
    """The JSON value a 200 carries, else None."""
    if status != 200:
        return None
    try:
        return json.loads(body)
    except ValueError:
        return None


def wait_ready(port: int, started: float) -> float:
    """Seconds from `started` until `/healthz` answers 200."""
    while time.monotonic() - started < READY_WITHIN_S + 4:
        try:
            if request(port, "GET", "/healthz")[0] == 200:
                return time.monotonic() - started
        except (OSError, http.client.HTTPException):
            pass
        time.sleep(0.01)
    raise SystemExit("/healthz never answered 200")


def expect(failures: list[str], ok: bool, what: str) -> None:
    print(f"  {'ok ' if ok else 'FAIL'} {what}")
    if not ok:
        failures.append(what)


def check_routes(port: int, git_sha: str, failures: list[str]) -> None:
    status, headers, body = request(port, "GET", "/api/version")
    version = json_body(status, body)
    named = isinstance(version, dict) and version.get("git_sha") == git_sha
    expect(failures, named, f"/api/version names {git_sha}: {body!r}")

    status, headers, body = request(port, "GET", "/api/examples")
    index = json_body(status, body)
    entries = index if isinstance(index, list) else []
    fields = {"name", "file", "milestone", "description"}
    expect(
        failures,
        len(entries) > 0 and all(isinstance(e, dict) and set(e) == fields for e in entries),
        f"/api/examples lists {len(entries)} examples with {sorted(fields)}",
    )

    status, headers, body = request(port, "GET", "/api/examples/fib")
    detail = json_body(status, body)
    source = detail.get("source") if isinstance(detail, dict) else None
    expect(failures, isinstance(source, str) and "fn fib(" in source, "/api/examples/fib has its source")

    for path, content_type in [("/", "text/html"), ("/pkg/typhoon_rt.wasm", "application/wasm")]:
        status, headers, body = request(port, "GET", path)
        got = headers.get("content-type", "")
        expect(failures, status == 200 and got.startswith(content_type), f"GET {path}: {status} {got}")

    status, headers, _ = request(port, "POST", "/healthz")
    expect(
        failures,
        status == 405 and headers.get("allow") == "GET, HEAD",
        f"POST /healthz without a body: {status} {headers}",
    )

    # The body is announced but never sent.
    sent = time.monotonic()
    try:
        refused: int | str = request(port, "POST", "/healthz", {"Content-Length": "1"})[0]
    except (OSError, http.client.HTTPException) as err:
        refused = f"no answer ({err})"
    took = time.monotonic() - sent
    expect(
        failures,
        refused == 413 and took <= REFUSE_WITHIN_S,
        f"POST /healthz with a body: {refused} after {took:.3f}s (limit {REFUSE_WITHIN_S}s)",
    )

    status, _, _ = request(port, "GET", "/no-such-file")
    expect(failures, status == 404, f"GET /no-such-file: {status}")


def check_log(container: str, port: int, failures: list[str]) -> None:
    path = f"/log-probe-{uuid.uuid4().hex}"
    request(port, "GET", path)
    sent = time.monotonic()
    want = f"GET {path} 404 "
    while True:
        logs = subprocess.run(["docker", "logs", container], capture_output=True, text=True).stderr
        elapsed = time.monotonic() - sent
        if want in logs:
            expect(
                failures,
                elapsed <= LOG_WITHIN_S,
                f"access log line in docker logs after {elapsed:.3f}s (limit {LOG_WITHIN_S}s)",
            )
            return
        if elapsed > LOG_WITHIN_S:
            break
        time.sleep(0.02)
    expect(failures, False, f"access log line {want!r} in docker logs within {LOG_WITHIN_S}s")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("image")
    parser.add_argument("--git-sha", required=True, help="the GIT_SHA the image was built with")
    args = parser.parse_args()
    failures: list[str] = []

    reported = int(docker("image", "inspect", args.image, "--format", "{{.Size}}"))
    container = f"typhoon-site-check-{uuid.uuid4().hex[:8]}"
    docker(
        "create", "--name", container, "--read-only", "--cap-drop", "ALL",
        "--security-opt", "no-new-privileges", "-p", "127.0.0.1::8080", args.image,
    )
    try:
        size = unpacked_size(container)
        expect(
            failures,
            size <= MAX_UNPACKED_BYTES,
            f"image unpacks to {size:,} bytes (limit {MAX_UNPACKED_BYTES:,}); "
            f"docker image inspect reports {reported:,}",
        )

        started = time.monotonic()
        docker("start", container)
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
