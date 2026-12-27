#!/usr/bin/env python3
"""Smoke-test the website image built from the Dockerfile (stdlib only).

    docker build --build-arg GIT_SHA="$(git rev-parse HEAD)" -t typhoon-site .
    python3 .github/scripts/check_site_image.py typhoon-site --git-sha "$(git rev-parse HEAD)"

It runs the image the way production does (read-only root file system, no
capabilities) and fails unless:

  1. the image's files, unpacked, add up to at most 40 MB (decimal). They are
     counted from `docker export`, because under the containerd image store
     (which GitHub's runners use) `docker image inspect` reports the
     compressed size; that number is printed for comparison only. None of them
     is a WebAssembly module: the site is static;
  2. `/healthz` answers 200 within 1 s of the container starting, as docker
     records it (`.State.StartedAt`), and within 5 s of `docker start` being
     called. The second limit only catches a hang: on GitHub's runners
     `docker start` alone takes most of a second;
  3. the routes answer as site/server.ty documents them: `/api/version` names
     the commit, `/api/examples` lists the index fields, an example has its
     source, `/`, `/healthz`, `/api/*`, and unhashed static files return
     `Cache-Control: no-cache`, the content-hashed CSS and JS linked from `/`
     are all there is under `/assets/` and return their MIME types and
     `Cache-Control: public, max-age=31536000, immutable`, the examples under
     `/examples/`, for hosts without the API, are the same as from the API,
     another method gets a 405 with `Allow`, a request with a body a 413
     without the server waiting for the body, 100 header fields are served but
     101 get a 431, and an unknown path a 404;
  4. a request's access-log line is in `docker logs` within 1 s;
  5. `docker stop` returns within 2 s and the container exits with status 0.
"""

from __future__ import annotations

import argparse
import http.client
import json
import re
import subprocess
import sys
import tarfile
import time
import uuid
from datetime import datetime

MAX_UNPACKED_BYTES = 40_000_000
READY_WITHIN_S = 1.0
START_WITHIN_S = 5.0
LOG_WITHIN_S = 1.0
STOP_WITHIN_S = 2.0
# A 413 is decided from the request head alone. A server that waited for the
# body instead would answer only when its 10 s request timeout ran out.
REFUSE_WITHIN_S = 1.0
# std.http.proto.MAX_HEADER_FIELDS: Host counts, as every header line does.
MAX_HEADER_FIELDS = 100
# RFC 3339 as docker prints it: UTC, up to nine fractional digits.
DOCKER_TIME_RE = re.compile(r"(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(?:\.(\d+))?(Z|[+-]\d\d:\d\d)")


def docker(*args: str) -> str:
    done = subprocess.run(["docker", *args], capture_output=True, text=True)
    if done.returncode != 0:
        raise SystemExit(f"docker {' '.join(args)} exited with {done.returncode}: {done.stderr.strip()}")
    return done.stdout.strip()


def docker_time(stamp: str) -> float:
    """Seconds since the epoch of a timestamp docker prints."""
    m = DOCKER_TIME_RE.fullmatch(stamp)
    if m is None:
        raise SystemExit(f"unexpected timestamp from docker: {stamp!r}")
    zone = "+00:00" if m[3] == "Z" else m[3]
    return datetime.fromisoformat(m[1] + zone).timestamp() + float(f"0.{m[2] or 0}")


def image_files(container: str) -> dict[str, int]:
    """The files in the container and their sizes, read from the tar stream
    that `docker export` writes; nothing is unpacked to disk."""
    with subprocess.Popen(["docker", "export", container], stdout=subprocess.PIPE) as proc:
        try:
            with tarfile.open(fileobj=proc.stdout, mode="r|") as tar:
                files = {member.name.removeprefix("./"): member.size for member in tar if not member.isdir()}
        except tarfile.TarError as err:
            proc.kill()
            raise SystemExit(f"docker export {container}: {err}") from err
        # The zero blocks that pad the archive out after its last member.
        proc.stdout.read()
    if proc.returncode != 0:
        raise SystemExit(f"docker export {container} exited with {proc.returncode}")
    return files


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


def fields_status(port: int, count: int) -> int | str:
    """The status of a `GET /healthz` whose head has exactly `count` header
    fields, Host among them (http.client adds none of its own here)."""
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=2)
    try:
        conn.putrequest("GET", "/healthz", skip_host=True, skip_accept_encoding=True)
        conn.putheader("Host", "localhost")
        for i in range(count - 1):
            conn.putheader(f"X-Field-{i}", "x")
        conn.endheaders()
        return conn.getresponse().status
    except (OSError, http.client.HTTPException) as err:
        return f"no answer ({err})"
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


def wait_ready(port: int, called: float) -> tuple[float, float]:
    """When `/healthz` first answers 200: the wall-clock time, and the seconds
    since `called` (a `time.monotonic()` taken just before `docker start`)."""
    while time.monotonic() - called < START_WITHIN_S:
        try:
            if request(port, "GET", "/healthz")[0] == 200:
                return time.time(), time.monotonic() - called
        except (OSError, http.client.HTTPException):
            pass
        time.sleep(0.01)
    raise SystemExit(f"/healthz did not answer 200 within {START_WITHIN_S}s of docker start")


def expect(failures: list[str], ok: bool, what: str) -> None:
    print(f"  {'ok ' if ok else 'FAIL'} {what}")
    if not ok:
        failures.append(what)


CACHE_NO_CACHE = "no-cache"
CACHE_IMMUTABLE = "public, max-age=31536000, immutable"
HASHED_CSS_RE = re.compile(r'href="\./(assets/style\.[0-9a-f]{10}\.css)"')
HASHED_MAIN_RE = re.compile(r'src="\./(assets/main\.[0-9a-f]{10}\.js)"')
# Where the Dockerfile puts what the server serves as `/assets/`.
ASSETS_DIR = "srv/web/assets/"


def check_headers(
    failures: list[str],
    label: str,
    status: int,
    headers: dict[str, str],
    content_type: str,
    cache_control: str,
) -> None:
    got_ct = headers.get("content-type", "")
    got_cc = headers.get("cache-control", "")
    got_cto = headers.get("x-content-type-options", "")
    expect(
        failures,
        status == 200
        and got_ct.startswith(content_type)
        and got_cc == cache_control
        and got_cto == "nosniff",
        f"{label}: {status} ct={got_ct!r} cc={got_cc!r} xcto={got_cto!r}",
    )


def check_page(port: int, assets: set[str], failures: list[str]) -> None:
    """The page and its assets; `assets` names every file under `/assets/`."""
    status, headers, body = request(port, "GET", "/")
    check_headers(failures, "GET /", status, headers, "text/html", CACHE_NO_CACHE)
    expect(
        failures,
        "cross-origin-opener-policy" not in headers and "cross-origin-embedder-policy" not in headers,
        "GET / omits COOP/COEP headers",
    )

    texts = {"/": body.decode("utf-8", errors="replace")}
    linked = set()
    for what, pattern, content_type in [
        ("CSS", HASHED_CSS_RE, "text/css"),
        ("main.js", HASHED_MAIN_RE, "text/javascript"),
    ]:
        match = pattern.search(texts["/"])
        expect(failures, match is not None, f"index.html references content-hashed {what}")
        if match is None:
            continue
        path = f"/{match.group(1)}"
        linked.add(match.group(1).removeprefix("assets/"))
        status, headers, body = request(port, "GET", path)
        check_headers(failures, f"GET {path}", status, headers, content_type, CACHE_IMMUTABLE)
        texts[path] = body.decode("utf-8", errors="replace")

    expect(failures, assets == linked, f"/assets/ holds only what index.html links to: {sorted(assets)}")
    mentions = sorted(path for path, text in texts.items() if ".wasm" in text)
    expect(failures, not mentions, f"no .wasm file is mentioned in {sorted(texts)}: {mentions}")


def check_static_examples(port: int, index: object, failures: list[str]) -> None:
    """The copies web/build.sh makes for hosts without the API: the same index
    and the same sources as site/examples.ty makes of the same files."""
    status, headers, body = request(port, "GET", "/examples/index.json")
    check_headers(failures, "GET /examples/index.json", status, headers, "application/json", CACHE_NO_CACHE)
    expect(failures, json_body(status, body) == index, "/examples/index.json equals /api/examples")

    differing = []
    for entry in index if isinstance(index, list) else []:
        status, _, body = request(port, "GET", f"/api/examples/{entry['name']}")
        detail = json_body(status, body)
        status, _, body = request(port, "GET", f"/examples/{entry['file']}")
        if status != 200 or not isinstance(detail, dict) or body.decode("utf-8") != detail.get("source"):
            differing.append(entry["file"])
    expect(failures, not differing, f"/examples/<file> equals the source from the API: {differing or 'all'}")


def check_routes(port: int, git_sha: str, assets: set[str], failures: list[str]) -> None:
    status, headers, _ = request(port, "GET", "/healthz")
    check_headers(failures, "GET /healthz", status, headers, "text/plain", CACHE_NO_CACHE)

    status, headers, body = request(port, "GET", "/api/version")
    version = json_body(status, body)
    named = isinstance(version, dict) and version.get("git_sha") == git_sha
    expect(failures, named, f"/api/version names {git_sha}: {body!r}")
    check_headers(failures, "GET /api/version", status, headers, "application/json", CACHE_NO_CACHE)

    status, headers, body = request(port, "GET", "/api/examples")
    index = json_body(status, body)
    entries = index if isinstance(index, list) else []
    fields = {"name", "file", "milestone", "description"}
    expect(
        failures,
        len(entries) > 0 and all(isinstance(e, dict) and set(e) == fields for e in entries),
        f"/api/examples lists {len(entries)} examples with {sorted(fields)}",
    )
    check_headers(failures, "GET /api/examples", status, headers, "application/json", CACHE_NO_CACHE)

    status, headers, body = request(port, "GET", "/api/examples/fib")
    detail = json_body(status, body)
    source = detail.get("source") if isinstance(detail, dict) else None
    expect(failures, isinstance(source, str) and "fn fib(" in source, "/api/examples/fib has its source")
    check_headers(failures, "GET /api/examples/fib", status, headers, "application/json", CACHE_NO_CACHE)

    check_page(port, assets, failures)
    check_static_examples(port, index, failures)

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

    for count, want in [(MAX_HEADER_FIELDS, 200), (MAX_HEADER_FIELDS + 1, 431)]:
        got = fields_status(port, count)
        expect(failures, got == want, f"GET /healthz with {count} header fields: {got}")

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
        files = image_files(container)
        size = sum(files.values())
        expect(
            failures,
            size <= MAX_UNPACKED_BYTES,
            f"image unpacks to {size:,} bytes (limit {MAX_UNPACKED_BYTES:,}); "
            f"docker image inspect reports {reported:,}",
        )
        modules = sorted(name for name in files if name.endswith(".wasm"))
        expect(failures, not modules, f"no WebAssembly module in the image: {modules}")
        assets = {name.removeprefix(ASSETS_DIR) for name in files if name.startswith(ASSETS_DIR)}

        called = time.monotonic()
        docker("start", container)
        port = int(docker("port", container, "8080/tcp").splitlines()[0].rsplit(":", 1)[1])
        ready_at, since_call = wait_ready(port, called)
        started_at = docker_time(docker("inspect", container, "--format", "{{.State.StartedAt}}"))
        since_start = ready_at - started_at
        expect(
            failures,
            since_start <= READY_WITHIN_S,
            f"/healthz 200 {since_start:.3f}s after the container started (limit {READY_WITHIN_S}s)",
        )
        expect(
            failures,
            since_call <= START_WITHIN_S,
            f"/healthz 200 {since_call:.3f}s after docker start was called (limit {START_WITHIN_S}s)",
        )

        check_routes(port, args.git_sha, assets, failures)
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
