#!/usr/bin/env python3
"""macOS runner report for the `CI` workflow, split by pool: self-hosted VMs vs GitHub-hosted.

    GH_TOKEN=... scripts/ci_runner_report.py --repo OWNER/NAME --since 7 [--workflow ci.yml]

Reads the completed runs of the workflow created in the last `--since` days, every attempt of
every job (`jobs?filter=all`) and the annotations of each non-green macOS job, and prints the
table of docs/ci.md, "macOS runner starvation", once per pool (a job is in the self-hosted pool
when its labels contain `nostromo-macos-vm`, hosted when a label starts with `macos-`; Linux jobs
are left out), then the flake rate per pool: job keys (head SHA + job name) that were red with a
test or build failure and later green on a re-run of the same commit. This is how each rollout
stage of the pool is judged (docs/self-hosted-runners.md, "Rollout").

Public data; a token (GH_TOKEN or GITHUB_TOKEN) only raises the rate limit. Standard library only.
"""

import argparse
import json
import os
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timedelta, timezone

API = "https://api.github.com"
SELF_HOSTED_LABEL = "nostromo-macos-vm"
POOLS = ("self-hosted", "hosted")
GREEN = frozenset({"success"})
LOST = ("not acquired by Runner", "lost communication with the server", "received a shutdown signal")
TIMEOUT = ("has timed out", "exceeded the maximum execution time")
SUPERSEDED = "higher priority waiting request"
_REPO = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$")


# ---------------------------------------------------------------------------
# Pure
# ---------------------------------------------------------------------------

def pool_of(job):
    labels = [str(label) for label in job.get("labels") or ()]
    if SELF_HOSTED_LABEL in labels:
        return "self-hosted"
    if any(label.startswith("macos-") for label in labels):
        return "hosted"
    return None


def _ts(value):
    if not value:
        return None
    return datetime.strptime(value, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc).timestamp()


def _minutes(start, end):
    a, b = _ts(start), _ts(end)
    if a is None or b is None or b < a:
        return None
    return (b - a) / 60.0


def percentile(values, p):
    """Linear interpolation between closest ranks; None for no values."""
    if not values:
        return None
    s = sorted(values)
    k = (len(s) - 1) * (p / 100.0)
    lo = int(k)
    hi = min(lo + 1, len(s) - 1)
    return s[lo] + (s[hi] - s[lo]) * (k - lo)


def classify(job, messages):
    """'green', 'failure', 'timeout', 'lost', 'superseded', 'skipped' or 'other'."""
    conclusion = job.get("conclusion")
    if conclusion in GREEN:
        return "green"
    if conclusion == "skipped":
        return "skipped"
    text = "\n".join(messages)
    if SUPERSEDED in text:
        return "superseded"
    if any(e in text for e in LOST) or (conclusion in ("failure", "cancelled") and not job.get("runner_name")
                                         and not job.get("steps")):
        return "lost"
    if conclusion == "timed_out" or any(e in text for e in TIMEOUT):
        return "timeout"
    if conclusion == "failure":
        return "failure"
    return "other"


def summarize(jobs, annotations):
    """{(pool, job name): row} over macOS jobs. `annotations` maps job id -> [message]."""
    rows = {}
    for job in jobs:
        pool = pool_of(job)
        if pool is None:
            continue
        kind = classify(job, annotations.get(job.get("id"), []))
        if kind == "skipped":
            continue
        row = rows.setdefault((pool, job.get("name") or "?"), {
            "jobs": 0, "queue": [], "green_run": [], "minutes": 0.0, "green": 0, "failure": 0,
            "timeout": 0, "lost": 0, "superseded": 0,
        })
        row["jobs"] += 1
        started = job.get("runner_name") and job.get("started_at")
        if started:
            wait = _minutes(job.get("created_at"), job.get("started_at"))
            if wait is not None:
                row["queue"].append(wait)
            run = _minutes(job.get("started_at"), job.get("completed_at"))
            if run is not None:
                row["minutes"] += run
                if kind == "green":
                    row["green_run"].append(run)
        if kind in ("green", "failure", "timeout", "lost", "superseded"):
            row[kind] += 1
    return rows


def flakes(jobs, annotations):
    """{pool: (flaky keys, keys with a test or build failure)}. A key is (head SHA, job name); it is
    flaky when a failure on one attempt is followed by a green attempt of the same commit."""
    by_key = {}
    for job in jobs:
        pool = pool_of(job)
        if pool is None:
            continue
        kind = classify(job, annotations.get(job.get("id"), []))
        order = (int(job.get("run_id") or 0), int(job.get("run_attempt") or 0))
        by_key.setdefault((job.get("head_sha"), job.get("name")), []).append((order, pool, kind))
    out = {p: [0, 0] for p in POOLS}
    for attempts in by_key.values():
        attempts.sort()
        first_failure = next((i for i, a in enumerate(attempts) if a[2] == "failure"), None)
        if first_failure is None:
            continue
        pool = attempts[first_failure][1]
        out[pool][1] += 1
        if any(a[2] == "green" for a in attempts[first_failure + 1:]):
            out[pool][0] += 1
    return {p: tuple(v) for p, v in out.items()}


def _f(value):
    return "-" if value is None else "%.1f" % value


def render(rows, flake_counts):
    out = []
    header = ("| Job | macOS jobs | Queue wait p50 / p90 (min) | Run time p50 / p90, green (min) | Runner minutes "
              "| Green | Test or build failure | Step timeout | Lost, no test failed | Cancelled by a newer push |")
    for pool in POOLS:
        out.append("### %s" % pool)
        out.append("")
        out.append(header)
        out.append("|---|---|---|---|---|---|---|---|---|---|")
        keyed = sorted(((n, r) for (p, n), r in rows.items() if p == pool), key=lambda nr: (-nr[1]["minutes"], nr[0]))
        for name, r in keyed:
            out.append("| `%s` | %d | %s / %s | %s / %s | %s | %d | %d | %d | %d | %d |" % (
                name, r["jobs"], _f(percentile(r["queue"], 50)), _f(percentile(r["queue"], 90)),
                _f(percentile(r["green_run"], 50)), _f(percentile(r["green_run"], 90)),
                "{:,.0f}".format(r["minutes"]), r["green"], r["failure"], r["timeout"], r["lost"], r["superseded"]))
        if not keyed:
            out.append("| (no jobs) | 0 | - | - | 0 | 0 | 0 | 0 | 0 | 0 |")
        flaky, failed = flake_counts.get(pool, (0, 0))
        rate = "%.0f%%" % (100.0 * flaky / failed) if failed else "n/a"
        out.append("")
        out.append("Flake rate (%s): %d of %d commit+job keys with a test or build failure went green on a "
                   "re-run (%s)." % (pool, flaky, failed, rate))
        out.append("")
    return "\n".join(out)


# ---------------------------------------------------------------------------
# I/O
# ---------------------------------------------------------------------------

def urllib_api(token):
    def api(path):
        req = urllib.request.Request(API + path)
        req.add_header("Accept", "application/vnd.github+json")
        req.add_header("X-GitHub-Api-Version", "2022-11-28")
        if token:
            req.add_header("Authorization", "Bearer " + token)
        with urllib.request.urlopen(req, timeout=60) as resp:
            return json.loads(resp.read())
    return api


def _pages(api, path, key, limit=50):
    page = 1
    while page <= limit:
        sep = "&" if "?" in path else "?"
        data = api("%s%sper_page=100&page=%d" % (path, sep, page))
        items = (data or {}).get(key) or []
        for item in items:
            yield item
        if len(items) < 100:
            return
        page += 1


def fetch(api, repo, since_days, workflow, now=None):
    """(jobs, annotations) for completed runs created in the window. Each job gets `run_id`."""
    now = time.time() if now is None else now
    since = datetime.fromtimestamp(now, timezone.utc) - timedelta(days=since_days)
    query = urllib.parse.urlencode({"status": "completed", "created": ">=" + since.strftime("%Y-%m-%dT%H:%M:%SZ")})
    base = "/repos/%s" % repo
    jobs, annotations = [], {}
    for run in _pages(api, "%s/actions/workflows/%s/runs?%s" % (base, urllib.parse.quote(workflow), query),
                      "workflow_runs"):
        if run.get("event") not in ("pull_request", "push", "workflow_dispatch"):
            continue
        for job in _pages(api, "%s/actions/runs/%d/jobs?filter=all" % (base, int(run["id"])), "jobs"):
            job.setdefault("run_id", run["id"])
            job.setdefault("head_sha", run.get("head_sha"))
            jobs.append(job)
            if pool_of(job) and job.get("conclusion") not in ("success", "skipped"):
                notes = api("%s/check-runs/%d/annotations?per_page=100" % (base, int(job["id"])))
                annotations[job["id"]] = [str(a.get("message") or "") for a in notes or ()]
    return jobs, annotations


def _repo(value):
    if not _REPO.match(value):
        raise argparse.ArgumentTypeError("repo must be OWNER/NAME")
    return value


def main(argv=None, api=None, out=sys.stdout, now=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--repo", required=True, type=_repo)
    parser.add_argument("--since", type=float, default=7.0, help="days (default 7)")
    parser.add_argument("--workflow", default="ci.yml", help="workflow file name (default ci.yml)")
    args = parser.parse_args(argv)
    if api is None:
        api = urllib_api(os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN") or "")
    try:
        jobs, annotations = fetch(api, args.repo, args.since, args.workflow, now=now)
    except (urllib.error.URLError, ValueError, KeyError) as exc:
        sys.stderr.write("ci_runner_report: %s\n" % exc)
        return 1
    out.write("macOS jobs of %s in %s, last %g day(s)\n\n" % (args.workflow, args.repo, args.since))
    out.write(render(summarize(jobs, annotations), flakes(jobs, annotations)) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
