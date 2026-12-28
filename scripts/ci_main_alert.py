#!/usr/bin/env python3
"""Keep one GitHub issue open while the PR checks are red on `main`.

    python3 -I scripts/ci_main_alert.py --repo OWNER/NAME --run-id N [--dry-run]

Called by .github/workflows/ci-main-alert.yml when a `CI` run completes. There is one issue per kind of
`main` run (scripts/ci_main_runs.py), because a green push run says nothing about what only the
scheduled full run checks. A real failure opens the issue of its kind, or comments on the open one; the
next green run of that kind comments and closes it.

It does nothing for a run that is not a `main` run, a run with a newer finished run of its kind (that
run's own event decides), a cancelled run (superseded, or a person's cancel), and a run whose only
failures are lost macOS runners. What counts as lost is decided by scripts/ci_rerun_lost_runners.py.
docs/ci.md, "main: push runs, the scheduled full run and the red-main issue". Standard library only;
Python 3.9+.
"""

import argparse
import importlib.util
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
TITLES = {
    "push": "PR checks failing on main (push runs)",
    "full": "PR checks failing on main (scheduled full run)",
}
KIND_NAMES = {"push": "push run", "full": "scheduled full run"}
DISPATCH_SUFFIX = " (dispatch)"
FAILED = frozenset({"failure", "timed_out"})
MAX_COMMITS = 30
MAX_SUBJECT = 120
MAX_ISSUE_PAGES = 10


def _load(filename):
    """A sibling script, imported by path (`-I` keeps the script's directory off sys.path)."""
    spec = importlib.util.spec_from_file_location(filename[:-3], os.path.join(HERE, filename))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


main_runs = _load("ci_main_runs.py")
lost = _load("ci_rerun_lost_runners.py")


# ---------------------------------------------------------------------------
# Pure parts
# ---------------------------------------------------------------------------

def sort_failures(jobs, annotations):
    """(real, following, reasons): the jobs that really failed, the failed aggregates that only follow
    their parts, and why every other job that did not pass is not a failure of `main`."""
    real, aggregates, reasons = [], [], []
    parts_all_passed = True
    for job in jobs:
        if job.get("conclusion") in lost.PASSING:
            continue
        # The jobs of a full run carry the dispatch suffix; the classifier knows the plain names.
        name = job.get("name") or "?"
        plain = name[: -len(DISPATCH_SUFFIX)] if name.endswith(DISPATCH_SUFFIX) else name
        kind, reason = lost.classify_job(dict(job, name=plain), annotations)
        failed = job.get("conclusion") in FAILED
        if kind == "ignore":
            if plain in lost.AGGREGATE_JOBS and failed:
                aggregates.append(job)
            continue
        parts_all_passed = False
        if failed and kind != "infra":
            real.append(job)
        else:
            reasons.append(reason)
    if aggregates and parts_all_passed:
        # Its own check failed (for example the Mac shards' test count), not a part.
        return aggregates, [], reasons
    return real, aggregates, reasons


def _subject(commit):
    """The first line of a commit message as a code span, where `@name` and `#1` do nothing."""
    first = ((commit.get("commit") or {}).get("message") or "").split("\n", 1)[0]
    text = "".join(c for c in first if c.isprintable()).replace("`", "'").strip()
    return "`%s` `%s`" % (str(commit.get("sha") or "")[:8], text[:MAX_SUBJECT] or "(no subject)")


def range_lines(repo, kind, head, green, comparison):
    if green is None:
        return ["Range: no green %s in the last %d." % (KIND_NAMES[kind], main_runs.PER_PAGE)]
    base = green["head_sha"]
    out = [
        "Range: last green %s was at %s (%s)." % (KIND_NAMES[kind], base, green.get("html_url")),
        "https://github.com/%s/compare/%s...%s" % (repo, base, head),
        "",
    ]
    if comparison is None:
        return out + ["The commit list could not be read; use the link."]
    commits = comparison.get("commits") or []
    shown = commits[:MAX_COMMITS]
    out += ["- " + _subject(c) for c in shown]
    rest = max(comparison.get("total_commits") or 0, len(commits)) - len(shown)
    if rest > 0:
        out.append("- and %d more" % rest)
    return out


def failure_body(repo, kind, run, real, following, green, comparison):
    head = run["head_sha"]
    out = ["The %s of `main` at %s failed: %s" % (KIND_NAMES[kind], head, run.get("html_url")), "", "Failing checks:", ""]
    out += ["- %s: %s" % (j.get("name"), j.get("html_url")) for j in real]
    out += ["- %s: %s (follows its parts)" % (j.get("name"), j.get("html_url")) for j in following]
    out += [""] + range_lines(repo, kind, head, green, comparison)
    out += [
        "",
        "To reproduce: `gh run view %d --log-failed` for the logs, and `make ci-remote` on a branch for a fresh run." % run["id"],
        "",
        "The next green %s closes this issue (docs/ci.md)." % KIND_NAMES[kind],
    ]
    return "\n".join(out)


# ---------------------------------------------------------------------------
# I/O
# ---------------------------------------------------------------------------

def open_issue(call, base, title):
    """The number of the open issue with exactly this title, or None. Pull requests are not issues."""
    for page in range(1, MAX_ISSUE_PAGES + 1):
        items = call("GET", "%s/issues?state=open&per_page=100&page=%d" % (base, page))
        for item in items:
            if item.get("title") == title and "pull_request" not in item:
                return item["number"]
        if len(items) < 100:
            break
    return None


def compare(call, base, green, head):
    """The comparison, or None: a missing commit list must not lose the alert."""
    try:
        return call("GET", "%s/compare/%s...%s" % (base, green["head_sha"], head))
    except Exception as exc:  # noqa: BLE001
        print("could not compare with the last green run: %s" % exc, file=sys.stderr)
        return None


def main(argv=None, api=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--repo", required=True, type=lost._repo)
    parser.add_argument("--run-id", required=True, type=lost._run_id)
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args(argv)
    call = main_runs.api(os.environ["GITHUB_TOKEN"]) if api is None else api
    base = "/repos/%s" % args.repo
    run = call("GET", "%s/actions/runs/%d" % (base, args.run_id))

    kind = main_runs.kind_of(run)
    if kind is None:
        print("not a main run: nothing to do")
        return 0
    conclusion = run.get("conclusion")
    if conclusion not in ("success", "failure"):
        print("the %s concluded %s: nothing to do" % (KIND_NAMES[kind], conclusion))
        return 0
    newest = main_runs.newest_finished(call, args.repo, kind)
    if newest is not None and newest["id"] > run["id"]:
        print("stale: the newer %s %d has finished and decides" % (KIND_NAMES[kind], newest["id"]))
        return 0

    title = TITLES[kind]
    if conclusion == "success":
        number = open_issue(call, base, title)
        if number is None:
            print("green, and no open issue")
            return 0
        print("green: closing issue #%d" % number)
        if not args.dry_run:
            call("POST", "%s/issues/%d/comments" % (base, number),
                 {"body": "Green again at %s: %s" % (run["head_sha"], run.get("html_url"))})
            call("PATCH", "%s/issues/%d" % (base, number), {"state": "closed", "state_reason": "completed"})
        return 0

    jobs = call("GET", "%s/actions/runs/%d/jobs?filter=latest&per_page=100" % (base, args.run_id))["jobs"]
    annotations = {
        job["id"]: call("GET", "%s/check-runs/%d/annotations?per_page=100" % (base, job["id"]))
        for job in jobs
        if lost.is_macos(job) and job.get("conclusion") not in lost.PASSING
    }
    if lost.decide(run, jobs, annotations)[0]:
        print("every failure is a lost macOS runner: the lost-runner re-run handles it")
        return 0
    real, following, reasons = sort_failures(jobs, annotations)
    if not real:
        print("no real failure, so no issue:")
        for reason in reasons:
            print("  " + reason)
        return 0

    green = main_runs.newest_green(call, args.repo, kind, before_id=run["id"], max_pages=1)
    comparison = compare(call, base, green, run["head_sha"]) if green else None
    body = failure_body(args.repo, kind, run, real, following, green, comparison)
    number = open_issue(call, base, title)
    print("%s: %s\n\n%s" % ("open an issue" if number is None else "comment on issue #%d" % number, title, body))
    if args.dry_run:
        return 0
    if number is None:
        call("POST", "%s/issues" % base, {"title": title, "body": body})
    else:
        call("POST", "%s/issues/%d/comments" % (base, number), {"body": body})
    return 0


if __name__ == "__main__":
    sys.exit(main())
