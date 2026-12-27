#!/usr/bin/env python3
"""Run a workflow run again whose macOS jobs never got a runner (stdlib only).

    python3 .github/scripts/retry_macos_queue.py             # like retry-macos-queue.yml
    python3 .github/scripts/retry_macos_queue.py --dry-run   # only say what it would do
    python3 .github/scripts/retry_macos_queue.py --self-test

GitHub cancels a job that no hosted runner picks up within some 15 minutes,
which happens to macOS jobs when runners are short. That says nothing about the
commit, so the jobs may simply run again. Anything else must not: a retry would
hide a failing test, or undo what somebody cancelled on purpose.

The jobs run again only if all of this holds:

  1. The run ended as `failure` or `cancelled`, and it was attempt 1, 2 or 3.
  2. At least one job of that attempt ended as neither `success` nor `skipped`,
     and every such job
       - was cancelled,
       - has no steps, so it never started,
       - asks for a macOS runner: it has the label `macos` or `macos-...`, or no
         labels at all and the name of a job known to run on macOS,
       - has the annotation GitHub leaves on a job that got no runner.
  3. Nobody has started the run again in the meantime.

Otherwise the script says why not and exits with status 0. It exits with status
1, without running anything again, when it cannot tell: an API request fails, an
answer does not have the expected shape, or a list is incomplete or too long.

Read from the environment: GITHUB_REPOSITORY, RUN_ID, RUN_ATTEMPT,
RUN_CONCLUSION, GH_TOKEN and, optionally, GITHUB_API_URL.
"""

from __future__ import annotations

import argparse
import contextlib
import http.client
import http.server
import io
import json
import os
import re
import sys
import threading
import urllib.error
import urllib.parse
import urllib.request
from typing import Any, Iterator, Mapping, NamedTuple, Optional

# The first attempt and three retries.
MAX_ATTEMPTS = 4
NO_RUNNER = "was not acquired by Runner"
# The jobs on macOS in build-latest.yml and release.yml.
MACOS_JOBS = ("check (macos-latest)", "build (darwin-arm64)")
PER_PAGE = 100
MAX_PAGES = 20
TIMEOUT = 30


class RetryError(Exception):
    """The script cannot tell whether to run the jobs again."""


class Job(NamedTuple):
    id: int
    name: str
    conclusion: Optional[str]
    steps: int
    labels: list[str]


def checked(value: Any, kind: type, what: str) -> Any:
    """`value`, if it is exactly a `kind`: True is no int here."""
    if type(value) is not kind:
        raise RetryError(f"the API gave {what} as {type(value).__name__}, not {kind.__name__}")
    return value


def field(record: dict[str, Any], key: str, kind: type, what: str) -> Any:
    if key not in record:
        raise RetryError(f"the API gave {what} without {key!r}")
    return checked(record[key], kind, f"{key!r} of {what}")


def number(record: dict[str, Any], key: str, least: int, what: str) -> int:
    value = field(record, key, int, what)
    if value < least:
        raise RetryError(f"the API gave {key!r} of {what} as {value}")
    return value


def text_or_null(record: dict[str, Any], key: str, what: str) -> Optional[str]:
    if key in record and record[key] is None:
        return None
    return field(record, key, str, what)


class NoRedirect(urllib.request.HTTPRedirectHandler):
    """Makes a redirect an error, as it would take the token along."""

    def redirect_request(self, *args: Any, **kwargs: Any) -> None:
        return None


class GitHub:
    """The few requests of the REST API this script makes, for one repository."""

    def __init__(self, api_url: str, repository: str, token: str) -> None:
        self.base = f"{api_url.rstrip('/')}/repos/{repository}"
        self.token = token
        self.opener = urllib.request.build_opener(NoRedirect)

    def request(self, method: str, path: str) -> Any:
        """The decoded JSON answer, or None if the answer is empty."""
        request = urllib.request.Request(self.base + path, method=method)
        request.add_header("Accept", "application/vnd.github+json")
        request.add_header("Authorization", f"Bearer {self.token}")
        request.add_header("X-GitHub-Api-Version", "2022-11-28")
        request.add_header("User-Agent", "retry-macos-queue")
        try:
            with self.opener.open(request, timeout=TIMEOUT) as response:
                body = response.read()
            return json.loads(body) if body.strip() else None
        except urllib.error.HTTPError as err:
            detail = err.read(300).decode("utf-8", "replace")
            raise RetryError(f"{method} {path}: HTTP {err.code}: {detail!r}") from err
        # URLError and timeouts are OSErrors, bad JSON and bad UTF-8 ValueErrors.
        except (OSError, http.client.HTTPException, ValueError) as err:
            raise RetryError(f"{method} {path}: {err}") from err

    def pages(self, path: str) -> Iterator[Any]:
        """The pages of a list. The caller stops at the last one: to ask for more
        than MAX_PAGES is an error."""
        for page in range(1, MAX_PAGES + 1):
            yield self.request("GET", f"{path}?per_page={PER_PAGE}&page={page}")
        raise RetryError(f"{path} has more than {MAX_PAGES} pages")

    def job(self, record: Any) -> Job:
        checked(record, dict, "a job")
        name = field(record, "name", str, "a job")
        what = f"job {name!r}"
        job_id = number(record, "id", 1, what)
        labels = field(record, "labels", list, what)
        for label in labels:
            checked(label, str, f"a label of {what}")
        # The id of a job is that of its check run, which is where its annotations are.
        if "check_run_url" in record and record["check_run_url"] != f"{self.base}/check-runs/{job_id}":
            raise RetryError(f"{what} has another check run than {job_id}: {record['check_run_url']!r}")
        steps = len(field(record, "steps", list, what))
        return Job(job_id, name, text_or_null(record, "conclusion", what), steps, labels)

    def jobs(self, run_id: int, attempt: int) -> list[Job]:
        """All jobs of one attempt of a run. One that is missing could be a real
        failure, so the list has to agree with the count of its first page."""
        jobs: dict[int, Job] = {}
        total = None
        for page in self.pages(f"/actions/runs/{run_id}/attempts/{attempt}/jobs"):
            checked(page, dict, "a page of jobs")
            count = number(page, "total_count", 0, "a page of jobs")
            if total is None:
                total = count
            if count != total:
                raise RetryError(f"the API counted {total} jobs, then {count}")
            records = field(page, "jobs", list, "a page of jobs")
            for job in map(self.job, records):
                if job.id in jobs:
                    raise RetryError(f"the API lists job {job.id} twice")
                jobs[job.id] = job
            if len(jobs) > total or (len(jobs) < total and len(records) < PER_PAGE):
                raise RetryError(f"the API lists {len(jobs)} jobs but counts {total}")
            if len(jobs) == total:
                break
        return list(jobs.values())

    def got_no_runner(self, job: Job) -> bool:
        """Whether GitHub noted on the job that no runner picked it up."""
        for page in self.pages(f"/check-runs/{job.id}/annotations"):
            notes = [
                text_or_null(checked(note, dict, "an annotation"), "message", "an annotation")
                for note in checked(page, list, "a page of annotations")
            ]
            if any(NO_RUNNER in (note or "") for note in notes):
                return True
            if len(notes) < PER_PAGE:
                break
        return False


def wants_macos(job: Job) -> bool:
    """Whether the job asks for a macOS runner. The labels decide if there are any,
    as a job on Linux may well have `macos` in its name."""
    if job.labels:
        return any(label == "macos" or label.startswith("macos-") for label in map(str.lower, job.labels))
    return job.name in MACOS_JOBS


def reason_against(github: GitHub, run_id: int, attempt: int, conclusion: str) -> Optional[str]:
    """Why the jobs of the run must not run again, or None if they may."""
    if conclusion not in ("failure", "cancelled"):
        return f"the run ended as {conclusion!r}"
    if attempt >= MAX_ATTEMPTS:
        return f"this was attempt {attempt}, and {MAX_ATTEMPTS} are the most"

    bad = [job for job in github.jobs(run_id, attempt) if job.conclusion not in ("success", "skipped")]
    if not bad:
        return "no job failed or was cancelled"
    for job in bad:
        if job.conclusion != "cancelled":
            return f"job {job.name!r} ended as {job.conclusion!r}"
        if job.steps != 0:
            return f"job {job.name!r} was cancelled after it had started"
        if not wants_macos(job):
            return f"job {job.name!r} does not run on macOS"
    for job in bad:
        if not github.got_no_runner(job):
            return f"job {job.name!r} was cancelled, but not for want of a runner"

    run = checked(github.request("GET", f"/actions/runs/{run_id}"), dict, "the run")
    now, status = number(run, "run_attempt", 1, "the run"), field(run, "status", str, "the run")
    if (now, status) != (attempt, "completed"):
        return f"the run is at attempt {now} ({status}) by now"
    print("No runner for: " + ", ".join(repr(job.name) for job in bad))
    return None


def positive(env: Mapping[str, str], name: str) -> int:
    value = env.get(name, "")
    if not re.fullmatch("[1-9][0-9]{0,18}", value):
        raise RetryError(f"{name} is not a positive number: {value!r}")
    return int(value)


def retry(env: Mapping[str, str], dry_run: bool) -> None:
    repository = env.get("GITHUB_REPOSITORY", "")
    # `.` and `..` would make it another path.
    if not re.fullmatch(r"[\w.-]+/[\w.-]+", repository, re.ASCII) or {".", ".."} & set(repository.split("/")):
        raise RetryError(f"GITHUB_REPOSITORY is not a repository: {repository!r}")
    run_id, attempt = positive(env, "RUN_ID"), positive(env, "RUN_ATTEMPT")
    conclusion, token = env.get("RUN_CONCLUSION", ""), env.get("GH_TOKEN", "")
    if not conclusion or not token:
        raise RetryError("RUN_CONCLUSION and GH_TOKEN must be set")

    github = GitHub(env.get("GITHUB_API_URL") or "https://api.github.com", repository, token)
    reason = reason_against(github, run_id, attempt, conclusion)
    if reason is not None:
        print(f"Not running run {run_id} again: {reason}.")
    elif dry_run:
        print(f"Dry run: would start attempt {attempt + 1} of run {run_id}.")
    else:
        github.request("POST", f"/actions/runs/{run_id}/rerun-failed-jobs")
        print(f"Started attempt {attempt + 1} of run {run_id}.")


# --- self-test -------------------------------------------------------------
#
# Every case runs `main` against a local server that answers like the API. The
# checks raise instead of using `assert`, which PYTHONOPTIMIZE removes.


class SelfTestError(Exception):
    """Not a RetryError, so that `main`, which is under test, does not handle it."""


REPOSITORY = "owner/repo"
RUN = 7000
NOTE = f"The job {NO_RUNNER} of type hosted even after multiple attempts"
BUSY = "Due to capacity constraints, jobs targeting macOS arm64 runners may experience longer queue times."


def fake_job(name: str, conclusion: Optional[str], steps: int = 0, labels: Any = ("macos-latest",), notes: Any = ()) -> dict[str, Any]:
    """A job as the API lists it, plus the annotations of its check run."""
    return {
        "name": name,
        "conclusion": conclusion,
        "steps": [{"name": f"step {n}"} for n in range(steps)],
        "labels": list(labels),
        "notes": list(notes),
    }


def unserved(name: str, **changes: Any) -> dict[str, Any]:
    return {**fake_job(name, "cancelled", notes=(BUSY, NOTE)), **changes}


def without(key: str, job: dict[str, Any]) -> dict[str, Any]:
    """`job` for a `FakeApi` that leaves `key` out of its answer."""
    return {**job, "left out": key}


def passed(name: str) -> dict[str, Any]:
    return fake_job(name, "success", steps=9, labels=("ubuntu-latest",))


class FakeApi:
    """Answers for one run. `broken` maps a pattern for paths to (status, body), and
    `counts` a page to its `total_count`, if that is not the number of jobs."""

    def __init__(self, jobs: list[dict[str, Any]], attempt: int = 1, now: Any = None, broken: Any = None, counts: Any = None) -> None:
        self.url = ""
        self.jobs = [{"id": 100 + index, **job} for index, job in enumerate(jobs)]
        self.attempt = attempt
        self.now = now or {"run_attempt": attempt, "status": "completed"}
        self.broken = broken or {}
        self.counts = counts or {}
        self.requests: list[str] = []

    def answer(self, method: str, target: str, token: Optional[str]) -> tuple[int, bytes]:
        url = urllib.parse.urlsplit(target)
        self.requests.append(f"{method} {target}")
        if token != "Bearer secret":
            return 401, b"{}"
        for pattern, answer in self.broken.items():
            if re.search(pattern, target):
                return answer
        query = urllib.parse.parse_qs(url.query)
        size, page = (int(query.get(key, ["0"])[0]) for key in ("per_page", "page"))
        part = slice((page - 1) * size, page * size)
        runs = f"/repos/{REPOSITORY}/actions/runs/{RUN}"
        if (method, url.path) == ("GET", f"{runs}/attempts/{self.attempt}/jobs"):
            shown = [
                {"check_run_url": f"{self.url}/repos/{REPOSITORY}/check-runs/{job['id']}", **job}
                for job in self.jobs[part]
            ]
            for job in shown:
                job.pop(job.pop("left out", ""), None)
            return 200, json.dumps({"total_count": self.counts.get(page, len(self.jobs)), "jobs": shown}).encode()
        if (method, url.path) == ("GET", runs):
            return 200, json.dumps(self.now).encode()
        if (method, url.path) == ("POST", f"{runs}/rerun-failed-jobs"):
            return 201, b"{}"
        for job in self.jobs:
            if (method, url.path) == ("GET", f"/repos/{REPOSITORY}/check-runs/{job['id']}/annotations"):
                return 200, json.dumps([{"message": note} for note in job["notes"][part]]).encode()
        return 404, b"{}"


@contextlib.contextmanager
def serving(api: FakeApi) -> Iterator[str]:
    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            status, body = api.answer(self.command, self.path, self.headers.get("Authorization"))
            self.send_response(status)
            self.send_header("Content-Length", str(len(body)))
            if status == 302:
                self.send_header("Location", body.decode())
            self.end_headers()
            self.wfile.write(body)

        do_POST = do_GET

        def log_message(self, format: str, *args: Any) -> None:
            pass

    server = http.server.HTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.01})
    thread.start()
    api.url = f"http://127.0.0.1:{server.server_port}"
    try:
        yield api.url
    finally:
        server.shutdown()
        thread.join()
        server.server_close()


def expect(name: str, status: int, posts: int, text: str, jobs: Any, args: Any = (), **more: Any) -> None:
    """Runs `main` on `jobs` and checks its status, its output and what it posted.
    Of `more`, names in capitals are for the environment, others for `FakeApi`."""
    given = {key: more.pop(key) for key in list(more) if key.isupper()}
    api, out = FakeApi(list(jobs), **more), io.StringIO()
    with serving(api) as url, contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
        env = {
            "GITHUB_API_URL": url,
            "GITHUB_REPOSITORY": REPOSITORY,
            "GH_TOKEN": "secret",
            "RUN_ID": str(RUN),
            "RUN_ATTEMPT": str(api.attempt),
            "RUN_CONCLUSION": "failure",
        }
        got = main(list(args), {**env, **given})
    posted = [line for line in api.requests if not line.startswith("GET ")]
    wanted = [f"POST /repos/{REPOSITORY}/actions/runs/{RUN}/rerun-failed-jobs"] * posts
    if got != status or posted != wanted or text not in out.getvalue() or "secret" in out.getvalue():
        raise SelfTestError(
            f"{name!r}: wanted status {status}, {posts} POST(s) and {text!r}, "
            f"got status {got}, {posted} and:\n{out.getvalue()}"
        )


def self_test() -> int:
    linux, mac = passed("check (ubuntu-latest)"), unserved("check (macos-latest)")
    skipped = fake_job("site-image", "skipped", labels=())
    failed = fake_job("check (macos-latest)", "failure", steps=8)
    many = [passed(f"job {n}") for n in range(PER_PAGE)]

    def runs_again(name: str, *jobs: dict[str, Any], text: str = f"Started attempt 2 of run {RUN}.", **more: Any) -> None:
        expect(name, 0, 1, text, jobs, **more)

    def leaves(name: str, text: str, *jobs: dict[str, Any], **more: Any) -> None:
        expect(name, 0, 0, text, jobs, **more)

    def gives_up(name: str, text: str, *jobs: dict[str, Any], posts: int = 0, **more: Any) -> None:
        expect(name, 1, posts, text, jobs, **more)

    runs_again("one macOS job", linux, mac, skipped)
    runs_again("only a macOS job", mac)
    runs_again("two macOS jobs", linux, mac, unserved("build (darwin-arm64)"), skipped)
    runs_again("a cancelled run", linux, mac, RUN_CONCLUSION="cancelled")
    runs_again("the second attempt", linux, mac, attempt=2, text="Started attempt 3")
    runs_again("the third attempt", linux, mac, attempt=3, text="Started attempt 4")
    for label in ("macos", "macOS", "macos-26-xlarge", "macOS-latest"):
        runs_again(f"the label {label}", unserved("check", labels=["self-hosted", label]))
    for name in ("check (macos-latest)", "build (darwin-arm64)"):
        runs_again(f"no labels, {name}", unserved(name, labels=[]))
    runs_again("no check_run_url", without("check_run_url", mac))
    runs_again("one full page of jobs", *many[1:], mac)
    runs_again("the job on the second page", *many, mac)
    runs_again("two full pages of jobs", *many, *many[1:], mac)
    runs_again("as many pages of jobs as allowed", *many * (MAX_PAGES - 1), *many[1:], mac)
    runs_again("the annotation on the second page", unserved("check", notes=[BUSY] * PER_PAGE + [NOTE]))
    runs_again("the annotation at the end of the last page", unserved("check", notes=[BUSY] * (PER_PAGE * MAX_PAGES - 1) + [NOTE]))

    leaves("the fourth attempt", "this was attempt 4", linux, mac, attempt=4)
    leaves("a later attempt", "this was attempt 11", linux, mac, attempt=11)
    for conclusion in ("success", "timed_out", "startup_failure", "action_required"):
        leaves(conclusion, f"the run ended as '{conclusion}'", linux, mac, RUN_CONCLUSION=conclusion)
    leaves("nothing failed", "no job failed", linux, skipped)
    leaves("no jobs", "no job failed")
    leaves("a real failure on macOS", "ended as 'failure'", linux, failed)
    linux_failed = fake_job("check (ubuntu-latest)", "failure", steps=8, labels=("ubuntu-latest",))
    leaves("a failure on Linux", "job 'check (ubuntu-latest)' ended as 'failure'", linux_failed, mac)
    leaves("a failure after the macOS job", "ended as 'failure'", mac, linux_failed)
    leaves("another macOS job failed", "ended as 'failure'", mac, fake_job("build (darwin-arm64)", "failure", steps=3))
    leaves("a failure on the second page", "ended as 'failure'", mac, *many, linux_failed)
    leaves("a job that timed out", "ended as 'timed_out'", mac, unserved("build", conclusion="timed_out"))
    leaves("a job without a conclusion", "ended as None", mac, unserved("build", conclusion=None))
    leaves("cancelled by hand in the queue", "not for want of a runner", linux, unserved("check", notes=[]))
    leaves("cancelled by hand, runners short", "not for want of a runner", linux, unserved("check", notes=[BUSY, None]))
    leaves("cancelled by hand, a full page of annotations", "not for want of a runner", unserved("check", notes=[BUSY] * PER_PAGE))
    leaves("no request after the last page", "not for want of a runner", unserved("check", notes=[BUSY]), broken={"&page=2": (500, b"")})
    leaves("one of two cancelled by hand", "job 'build' was cancelled, but", mac, unserved("build", notes=[]))
    leaves("cancelled while running", "after it had started", linux, unserved("check", steps=[{"name": "Set up job"}]))
    leaves("Linux without a runner", "does not run on macOS", unserved("check", labels=["ubuntu-latest"]))
    leaves("Linux with macOS in its name", "does not run on macOS", unserved("clippy-macos-cross", labels=["ubuntu-latest"]))
    for label in ("not-macos", "macosx", "xmacos-latest", "darwin"):
        leaves(f"the label {label}", "does not run on macOS", unserved("check (macos-latest)", labels=[label]))
    for name in ("clippy-macos-cross", "check (macos-latest) 2", "build (darwin-x86_64)", "check"):
        leaves(f"no labels, {name}", "does not run on macOS", unserved(name, labels=[]))
    leaves("not over yet", "at attempt 1 (in_progress)", mac, now={"run_attempt": 1, "status": "in_progress"})
    leaves("started again meanwhile", "at attempt 2 (queued)", mac, now={"run_attempt": 2, "status": "queued"})
    leaves("finished again meanwhile", "at attempt 2 (completed)", mac, now={"run_attempt": 2, "status": "completed"})
    leaves("a dry run", "would start attempt 2", linux, mac, args=("--dry-run",))

    denied = (403, b'{"message": "Resource not accessible by integration"}')
    gives_up("the jobs cannot be read", "HTTP 500", mac, broken={"/jobs": (500, b"oops")})
    gives_up("the annotations cannot be read", "HTTP 403", mac, broken={"/annotations": denied})
    gives_up("the second page cannot be read", "HTTP 502", *many, mac, broken={"page=2": (502, b"")})
    gives_up("the run cannot be read", f"runs/{RUN}: HTTP 403", mac, broken={f"/runs/{RUN}$": denied})
    gives_up("no such run", "HTTP 404", mac, RUN_ID="7001")
    gives_up("the retry is refused", "HTTP 403", mac, posts=1, broken={"rerun-failed-jobs": denied})
    gives_up("a redirect", "HTTP 302", mac, broken={"/jobs": (302, b"/elsewhere")})
    gives_up("not JSON", "GET /actions/runs", mac, broken={"/jobs": (200, b"<html>")})
    gives_up("the second page of annotations cannot be read", "HTTP 403", unserved("check", notes=[BUSY] * PER_PAGE + [NOTE]), broken={"/annotations.*&page=2": denied})

    gives_up("a job missing from the page", "lists 1 jobs but counts 2", mac, counts={1: 2})
    gives_up("a job too many", "lists 2 jobs but counts 1", linux, mac, counts={1: 1})
    gives_up("jobs, but a count of 0", "lists 1 jobs but counts 0", mac, counts={1: 0})
    gives_up("an empty second page", f"lists {PER_PAGE} jobs but counts", *many[1:], mac, counts={1: PER_PAGE + 1, 2: PER_PAGE + 1})
    for count in (PER_PAGE, PER_PAGE + 2):
        gives_up("another count on the second page", f"counted {PER_PAGE + 1} jobs, then {count}", *many, mac, counts={2: count})
    gives_up("the same job twice", "lists job 7 twice", {**linux, "id": 7}, {**mac, "id": 7})
    gives_up("the same job on two pages", "lists job 100 twice", *many, {**mac, "id": 100})
    gives_up("too many pages of jobs", f"more than {MAX_PAGES} pages", *many * MAX_PAGES, mac)
    gives_up("too many pages of annotations", f"more than {MAX_PAGES} pages", unserved("check", notes=[BUSY] * PER_PAGE * MAX_PAGES + [NOTE]))

    shape = "the API gave "
    wrong_jobs: tuple[tuple[str, Any], ...] = (
        ("id", None), ("id", "100"), ("id", True), ("id", 100.0), ("id", 0), ("id", -1),
        ("name", None), ("name", 5), ("conclusion", False), ("conclusion", ["cancelled"]),
        ("steps", None), ("steps", {}), ("steps", ""), ("steps", 0),
        ("labels", None), ("labels", "macos-latest"), ("labels", {"macos-latest": 1}),
        ("labels", [None]), ("labels", ["macos-latest", 5]), ("labels", [["macos-latest"]]),
    )  # fmt: skip
    for key, value in wrong_jobs:
        gives_up(f"a job with {key} {value!r}", shape, linux, {**mac, key: value})
        gives_up(f"a job that passed with {key} {value!r}", shape, {**linux, key: value}, mac)
    for key in ("id", "name", "conclusion", "steps", "labels"):
        gives_up(f"a job without {key}", f"without {key!r}", without(key, mac))
    for url in (None, "", "https://example.com/repos/owner/repo/check-runs/100", f"/repos/{REPOSITORY}/check-runs/100"):
        gives_up(f"the check run {url!r}", "another check run than 100", {**mac, "check_run_url": url})
    for body in ("", "null", "[]", "{}", '{"total_count": 1}', '{"jobs": []}'):
        gives_up(f"jobs as {body!r}", shape, mac, broken={"/jobs": (200, body.encode())})
    for jobs in ("null", "{}", '"x"', "[null]", "[[]]", "[1]"):
        gives_up(f"a list of jobs as {jobs}", shape, mac, broken={"/jobs": (200, b'{"total_count": 1, "jobs": %s}' % jobs.encode())})
    for count in ("null", '"1"', "true", "1.0", "-1", "[]"):
        gives_up(f"a count of {count}", shape, mac, broken={"/jobs": (200, b'{"total_count": %s, "jobs": []}' % count.encode())})
    for notes in ("", "null", "{}", "[null]", "[1]", "[[]]", "[{}]", '[{"message": 5}]', f'[{{"message": ["{NOTE}"]}}]', f'[{{"message": "{NOTE}"}}, 1]'):
        gives_up(f"annotations as {notes!r}", shape, mac, broken={"/annotations": (200, notes.encode())})
    for run in ("", "[]", "{}", *(f'{{"run_attempt": {n}, "status": "completed"}}' for n in ("null", "true", "1.0", '"1"', "0")), '{"run_attempt": 1, "status": null}'):
        gives_up(f"the run as {run!r}", shape, mac, broken={f"/runs/{RUN}$": (200, run.encode())})

    gives_up("a wrong token", "HTTP 401", mac, GH_TOKEN="other")
    gives_up("nobody answers", "GET /actions/runs", mac, GITHUB_API_URL="http://127.0.0.1:1")
    for key in ("GITHUB_REPOSITORY", "RUN_ID", "RUN_ATTEMPT", "RUN_CONCLUSION", "GH_TOKEN"):
        gives_up(f"{key} is empty", key, mac, **{key: ""})
    for key, value in (("RUN_ID", "7000/x"), ("RUN_ID", "7\n"), ("RUN_ATTEMPT", "0")):
        gives_up(f"{key} is {value!r}", key, mac, **{key: value})
    for repository in ("../repo", "./repo", "owner/..", "owner/.", "../..", "owner", "owner/repo/", "owner/repo/../x", "owner/re po"):
        gives_up(f"the repository {repository!r}", "is not a repository", mac, GITHUB_REPOSITORY=repository)

    print("retry_macos_queue.py self-test OK")
    return 0


def main(argv: Optional[list[str]] = None, env: Optional[Mapping[str, str]] = None) -> int:
    parser = argparse.ArgumentParser(description="Run a workflow run again whose macOS jobs never got a runner.")
    parser.add_argument("--dry-run", action="store_true", help="say what would happen, but start nothing")
    parser.add_argument("--self-test", action="store_true", help="run the tests of this script")
    args = parser.parse_args(argv)
    try:
        if args.self_test:
            return self_test()
        retry(os.environ if env is None else env, args.dry_run)
        return 0
    except RetryError as err:
        print(f"error: {err}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
