#!/usr/bin/env python3
"""Re-run a `CI` run's failed jobs once when every failure is a lost macOS runner, not a test.

    scripts/ci_rerun_lost_runners.py --repo OWNER/NAME --run-id N [--dry-run]

Called by .github/workflows/ci-rerun-lost-runners.yml when a `CI` run completes. It reads the run
and its jobs through the API and calls `POST /actions/runs/{id}/rerun-failed-jobs` at most once,
only when `decide()` says every failure is infrastructure on a macOS runner:

* the run is attempt 1 of a `pull_request` or `push` run, or of the scheduled full run (a dispatch
  on `main` by the workflow token; never a person's), that concluded `failure` or `cancelled`, from
  this repository (never a fork) and not superseded by a newer push to the same pull request or to
  `main`, or by any newer scheduled full run. A re-run of an older `main` push run would also wait in
  the workflow's push group and replace (cancel) the newer push run that is pending there;
* every job that did not pass is either the advisory launch smoke (ignored), a Linux aggregate
  (`Build & Lint`, `Rust tests`, `Swift tests (Mac app)`, `Python tooling tests`: their verdict
  follows their parts), or a macOS job with infrastructure evidence: it timed out, it was cancelled with a
  not-acquired, timeout, shutdown or lost-runner annotation, no step failed, or a step failed with
  such an annotation;
* no Linux job failed, no macOS job failed a test or a build, nothing was cancelled by a person or
  by a newer push;
* no job on the self-hosted pool's label (`nostromo-macos-vm`) failed for any reason: re-running
  failed jobs would reuse the run's stale routing and could queue on a dead host, so a person checks
  the pool and uses "Re-run all jobs", which routes again (docs/self-hosted-runners.md).

docs/ci.md, "Automatic re-run of a lost macOS runner", explains why only once. Standard library
only; Python 3.9+.
"""

import argparse
import json
import os
import re
import sys
import urllib.parse
import urllib.request

API = "https://api.github.com"
ADVISORY_JOBS = frozenset({"Launch smoke (advisory)"})
AGGREGATE_JOBS = frozenset({"Build & Lint", "Rust tests", "Swift tests (Mac app)", "Python tooling tests"})
PASSING = frozenset({"success", "skipped", "neutral"})
RERUN_EVENTS = frozenset({"pull_request", "push"})
RERUN_CONCLUSIONS = frozenset({"failure", "cancelled"})
# The scheduled full run, as scripts/ci_main_runs.py knows it (kept here too: the rerun workflow checks
# out only this file). In a dispatched run every job name ends with this suffix.
CI_PATH = ".github/workflows/ci.yml"
DISPATCHER = "github-actions[bot]"
DISPATCH_SUFFIX = " (dispatch)"
# Substrings of GitHub's own annotations.
SUPERSEDED = "higher priority waiting request"
HUMAN_CANCEL = "was canceled by"
INFRA_EVIDENCE = (
    "has timed out",
    "exceeded the maximum execution time",
    "received a shutdown signal",
    "lost communication with the server",
    "not acquired by Runner",
)
# The self-hosted macOS pool's custom label (docs/self-hosted-runners.md). Kept here, not imported:
# the rerun workflow checks out only this one file.
SELF_HOSTED_LABEL = "nostromo-macos-vm"
SELF_HOSTED_VETO = "self-hosted job: re-run all jobs after checking the pool, so routing is decided again"
_REPO = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$")


# ---------------------------------------------------------------------------
# Pure decision
# ---------------------------------------------------------------------------

def is_self_hosted(job):
    return SELF_HOSTED_LABEL in [str(label) for label in job.get("labels") or ()]


def is_macos(job):
    return is_self_hosted(job) or any(str(label).startswith("macos-") for label in job.get("labels") or ())


def is_scheduled_full_run(run):
    repo = (run.get("repository") or {}).get("full_name")
    return (
        run.get("event") == "workflow_dispatch"
        and run.get("head_branch") == "main"
        and run.get("path") == CI_PATH
        and bool(repo)
        and (run.get("head_repository") or {}).get("full_name") == repo
        and (run.get("triggering_actor") or {}).get("login") == DISPATCHER
    )


def plain_name(name):
    """The job name without the dispatch suffix, as the sets above spell it."""
    return name[: -len(DISPATCH_SUFFIX)] if name.endswith(DISPATCH_SUFFIX) else name


def _messages(annotations, job):
    return [str(a.get("message") or "") for a in annotations.get(job.get("id")) or ()]


def classify_job(job, annotations):
    """'pass', 'ignore', 'infra' or 'veto', with a reason."""
    name = job.get("name") or "?"
    conclusion = job.get("conclusion")
    if conclusion in PASSING:
        return "pass", ""
    if name in ADVISORY_JOBS:
        return "ignore", "%s is advisory" % name
    if not is_macos(job):
        if name in AGGREGATE_JOBS:
            return "ignore", "%s follows its parts" % name
        return "veto", "%s failed on a Linux runner (%s)" % (name, conclusion)
    if is_self_hosted(job):
        return "veto", "%s (%s) %s" % (name, conclusion, SELF_HOSTED_VETO)
    messages = _messages(annotations, job)
    if any(SUPERSEDED in m for m in messages):
        return "veto", "%s was cancelled by a newer push" % name
    if any(HUMAN_CANCEL in m for m in messages):
        return "veto", "%s: the run was cancelled by a person" % name
    # Only the matched phrase is ever printed, never the annotation text itself.
    evidence = next((e for e in INFRA_EVIDENCE for m in messages if e in m), None)
    if conclusion == "timed_out":
        return "infra", "%s timed out on a macOS runner" % name
    if conclusion == "cancelled":
        # A lost runner says so ("not acquired by Runner", a timeout, a shutdown). A cancel with no such
        # annotation may be a person's: never re-run it.
        if evidence:
            return "infra", "%s cancelled on a macOS runner (%s)" % (name, evidence)
        return "veto", "%s was cancelled with no lost-runner or timeout annotation" % name
    if conclusion != "failure":
        return "veto", "%s concluded %s" % (name, conclusion)
    if not any(s.get("conclusion") == "failure" for s in job.get("steps") or ()):
        return "infra", "%s failed with no failed step (lost runner)" % name
    if evidence:
        return "infra", "%s failed a step with an infrastructure annotation (%s)" % (name, evidence)
    return "veto", "%s failed a step with no infrastructure annotation (a test or build failure)" % name


def superseded(run, recent_runs):
    """A run with a newer run of the same workflow that takes its place (`recent_runs` are of its event and
    branch): a different head, or, for the scheduled full run, any newer one of those."""
    full = is_scheduled_full_run(run)
    return any(
        r.get("id", 0) > run.get("id", 0)
        and r.get("workflow_id") == run.get("workflow_id")
        and (is_scheduled_full_run(r) if full else r.get("head_sha") != run.get("head_sha"))
        for r in recent_runs
    )


def decide(run, jobs, annotations, recent_runs=()):
    """(rerun, reasons). Pure: every input is API JSON already fetched."""
    if run.get("run_attempt") != 1:
        return False, ["run attempt is %r; only attempt 1 is ever re-run" % run.get("run_attempt")]
    if run.get("event") not in RERUN_EVENTS and not is_scheduled_full_run(run):
        return False, ["event %r is not pull_request, push or the scheduled full run" % run.get("event")]
    if run.get("conclusion") not in RERUN_CONCLUSIONS:
        return False, ["run concluded %r" % run.get("conclusion")]
    repo = (run.get("repository") or {}).get("full_name")
    head_repo = (run.get("head_repository") or {}).get("full_name")
    if not repo or head_repo != repo:
        return False, ["head repository %r is not %r (a fork is never re-run)" % (head_repo, repo)]
    if superseded(run, recent_runs):
        if is_scheduled_full_run(run):
            return False, ["a newer scheduled full run takes this one's place"]
        where = "the pull request" if run.get("event") == "pull_request" else "the branch"
        return False, ["a newer push to %s has its own run" % where]
    infra, vetoes, notes = [], [], []
    for job in jobs:
        kind, reason = classify_job(dict(job, name=plain_name(job.get("name") or "?")), annotations)
        {"infra": infra, "veto": vetoes, "ignore": notes}.get(kind, []).append(reason)
    if vetoes:
        return False, vetoes + notes
    if not infra:
        return False, ["no lost macOS runner to re-run"] + notes
    return True, infra + notes


# ---------------------------------------------------------------------------
# I/O
# ---------------------------------------------------------------------------

def _urllib_api(token):
    def api(method, path):
        req = urllib.request.Request(API + path, method=method, data=b"" if method == "POST" else None)
        req.add_header("Accept", "application/vnd.github+json")
        req.add_header("Authorization", "Bearer " + token)
        req.add_header("X-GitHub-Api-Version", "2022-11-28")
        with urllib.request.urlopen(req, timeout=30) as resp:
            body = resp.read()
        return json.loads(body) if body else None
    return api


def _run_id(value):
    if not value.isdigit():
        raise argparse.ArgumentTypeError("run id must be a number")
    return int(value)


def _repo(value):
    if not _REPO.match(value):
        raise argparse.ArgumentTypeError("repo must be OWNER/NAME")
    return value


def main(argv=None, api=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--repo", required=True, type=_repo)
    parser.add_argument("--run-id", required=True, type=_run_id)
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args(argv)
    if api is None:
        api = _urllib_api(os.environ["GITHUB_TOKEN"])
    base = "/repos/%s" % args.repo
    run = api("GET", "%s/actions/runs/%d" % (base, args.run_id))
    jobs = api("GET", "%s/actions/runs/%d/jobs?filter=latest&per_page=100" % (base, args.run_id))["jobs"]
    annotations = {
        job["id"]: api("GET", "%s/check-runs/%d/annotations?per_page=100" % (base, job["id"]))
        for job in jobs
        if is_macos(job) and job.get("conclusion") not in PASSING
    }
    recent = []
    if (run.get("event") in RERUN_EVENTS or is_scheduled_full_run(run)) and run.get("head_branch"):
        query = urllib.parse.urlencode(
            {"event": run["event"], "branch": run["head_branch"], "per_page": 20}
        )
        recent = api(
            "GET", "%s/actions/workflows/%d/runs?%s" % (base, int(run["workflow_id"]), query)
        )["workflow_runs"]
    rerun, reasons = decide(run, jobs, annotations, recent)
    print("rerun: %s" % ("yes" if rerun else "no"))
    for reason in reasons:
        print("  " + reason)
    if rerun and not args.dry_run:
        api("POST", "%s/actions/runs/%d/rerun-failed-jobs" % (base, args.run_id))
        print("re-ran the failed jobs of run %d (attempt 2)" % args.run_id)
    return 0


if __name__ == "__main__":
    sys.exit(main())
