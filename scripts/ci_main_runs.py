#!/usr/bin/env python3
"""Which runs of the `CI` workflow verify `main`, and small lookups over them. A library, not a command.

Two kinds of run verify `main` (docs/ci.md, "main: push runs, the scheduled full run and the
red-main issue"):

* `push`: the run of a push to `main`. It skips the job groups that nothing since the last green
  run can affect.
* `full`: the scheduled full run, a `workflow_dispatch` of `ci.yml` on `main` with `only=all` made
  by .github/workflows/ci-scheduled-full.yml with the workflow token. It skips nothing.

A person's dispatch on `main`, a pull request, a fork and any other workflow are neither. Imported by
file path (the callers run under `python3 -I`). Standard library only; Python 3.9+.
"""

import json
import urllib.parse
import urllib.request

API = "https://api.github.com"
CI_WORKFLOW = "ci.yml"
CI_PATH = ".github/workflows/ci.yml"
MAIN = "main"
# Who a run dispatched with `GITHUB_TOKEN` is triggered by. The one line to change if GitHub says otherwise.
DISPATCHER = "github-actions[bot]"
EVENTS = {"push": "push", "full": "workflow_dispatch"}
ACTIVE_STATUSES = frozenset({"queued", "in_progress", "waiting", "requested", "pending"})
PER_PAGE = 100


def api(token):
    """A callable `(method, path, body=None)` that returns the parsed JSON, or None for an empty body."""
    def call(method, path, body=None):
        data = json.dumps(body).encode() if body is not None else (b"" if method == "POST" else None)
        req = urllib.request.Request(API + path, method=method, data=data)
        req.add_header("Accept", "application/vnd.github+json")
        req.add_header("Authorization", "Bearer " + token)
        req.add_header("X-GitHub-Api-Version", "2022-11-28")
        with urllib.request.urlopen(req, timeout=30) as resp:
            payload = resp.read()
        return json.loads(payload) if payload else None
    return call


def _ci_on_main(run):
    repo = (run.get("repository") or {}).get("full_name")
    return (
        bool(repo)
        and (run.get("head_repository") or {}).get("full_name") == repo
        and run.get("head_branch") == MAIN
        and run.get("path") == CI_PATH
    )


def is_push_run(run):
    return run.get("event") == "push" and _ci_on_main(run)


def is_scheduled_full_run(run):
    return (
        run.get("event") == "workflow_dispatch"
        and (run.get("triggering_actor") or {}).get("login") == DISPATCHER
        and _ci_on_main(run)
    )


def kind_of(run):
    """`push`, `full`, or None for a run that does not verify `main`."""
    if is_push_run(run):
        return "push"
    if is_scheduled_full_run(run):
        return "full"
    return None


def _runs(call, repo, kind, max_pages):
    """The runs of `kind`, newest first, from at most `max_pages` pages of runs of its event on `main`."""
    for page in range(1, max_pages + 1):
        query = urllib.parse.urlencode(
            {"event": EVENTS[kind], "branch": MAIN, "per_page": PER_PAGE, "page": page})
        runs = call("GET", "/repos/%s/actions/workflows/%s/runs?%s" % (repo, CI_WORKFLOW, query))["workflow_runs"]
        for run in runs:
            if kind_of(run) == kind:
                yield run
        if len(runs) < PER_PAGE:
            return


def newest_green(call, repo, kind, before_id=None, max_pages=2):
    """The newest run of `kind` that completed with `success` (older than `before_id` when given), or None."""
    for run in _runs(call, repo, kind, max_pages):
        if before_id is not None and run["id"] >= before_id:
            continue
        if run.get("status") == "completed" and run.get("conclusion") == "success":
            return run
    return None


def newest_finished(call, repo, kind):
    """The newest completed run of `kind` that was not cancelled, or None."""
    for run in _runs(call, repo, kind, 1):
        if run.get("status") == "completed" and run.get("conclusion") != "cancelled":
            return run
    return None


def full_runs_active(call, repo):
    """The scheduled full runs that are queued or running."""
    return [r for r in _runs(call, repo, "full", 1) if r.get("status") in ACTIVE_STATUSES]
