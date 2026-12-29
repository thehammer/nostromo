#!/usr/bin/env python3
"""Keep one GitHub issue open while the PR checks are red on `main`.

    python3 -I scripts/ci_main_alert.py --repo OWNER/NAME --run-id N [--dry-run [--replay]]

Called by .github/workflows/ci-main-alert.yml when a `CI` run completes. There is one issue per kind of
`main` run (scripts/ci_main_runs.py), because a green push run says nothing about what only the
scheduled full run checks. A real failure opens the issue of its kind, or comments on the open one; the
next green run of that kind comments and closes it.

It does nothing for a run that is not a `main` run, a run with a newer finished run of its kind (that
run's own event decides), and a failure that the lost-runner re-run is about to retry. Once no re-run
follows, a lost or timed-out macOS job is a failure. A cancel is not a failure, but a check that had
already really failed in a cancelled run still is; lost macOS jobs count there only if one of them is why
the run was cancelled and no person cancelled it. What counts as lost, and what is re-run, is decided by
scripts/ci_rerun_lost_runners.py. A new issue is assigned to the repository owner, if GitHub accepts that.
A `main` whose runs never finish is scripts/ci_main_unverified.py's job.

`--dry-run` (or ALERT_DRY_RUN=true) writes nothing. `--replay` (or ALERT_REPLAY=true) also skips the
stale check, to try a past run, and is accepted only with a dry run.
docs/ci.md, "main: push runs, the scheduled full run and the red-main issue". Standard library only;
Python 3.9+.
"""

import argparse
import importlib.util
import os
import re
import sys
import urllib.error
import urllib.parse

HERE = os.path.dirname(os.path.abspath(__file__))
TITLES = {
    "push": "PR checks failing on main (push runs)",
    "full": "PR checks failing on main (scheduled full run)",
}
KIND_NAMES = {"push": "push run", "full": "scheduled full run"}
# Who the issues opened with the workflow token belong to. Anyone can open one with our title.
ISSUE_AUTHOR = "github-actions[bot]"
FAILED = frozenset({"failure", "timed_out"})
MAX_COMMITS = 30
MAX_SUBJECT = 120
PR_SUFFIX = re.compile(r" \(#\d{1,9}\)$")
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

def annotated(job, annotations, *phrases):
    """Whether one of the job's annotations contains one of `phrases`."""
    return any(p in str(n.get("message") or "") for n in annotations.get(job.get("id")) or () for p in phrases)


def lost_mac_job(jobs, annotations):
    """Whether a macOS job was lost: stopped by its time limit, or never acquired by a runner. GitHub
    reports that job, and often the whole run, as `cancelled`."""
    return any(
        lost.is_macos(j)
        and j.get("conclusion") not in lost.PASSING
        and (j.get("conclusion") == "timed_out" or annotated(j, annotations, *lost.INFRA_EVIDENCE))
        for j in jobs
    )


def sort_failures(jobs, annotations, *, count_lost=True):
    """(real, following, reasons): the jobs that really failed, the failed aggregates that only follow
    their parts, and why every other job that did not pass is not a failure of `main`.

    Called once no automatic re-run follows, so a lost or timed-out macOS job is a failure too; it carries a
    `note` saying so. The exception: a newer push cancelled part of the run and nothing else really failed,
    so that newer run decides. A failed job that a person cancelled is never a failure. `count_lost=False`
    is for a cancelled run that no lost runner explains: neither a lost job nor an aggregate alone counts."""
    real, lost_jobs, aggregates, reasons = [], [], [], []
    parts_all_passed, replaced = True, False
    for job in jobs:
        if job.get("conclusion") in lost.PASSING:
            continue
        name = job.get("name") or "?"
        plain = lost.plain_name(name)
        kind, reason = lost.classify_job(dict(job, name=plain), annotations)
        failed = job.get("conclusion") in FAILED
        if kind == "ignore":
            if plain in lost.AGGREGATE_JOBS and failed:
                aggregates.append(job)
            continue
        parts_all_passed = False
        replaced = replaced or annotated(job, annotations, lost.SUPERSEDED)
        if failed and annotated(job, annotations, lost.HUMAN_CANCEL):
            reasons.append("%s: the run was cancelled by a person" % plain)
        elif kind == "infra" and count_lost:
            why = reason[len(plain) + 1:]
            lost_jobs.append(dict(job, note=why + "; not re-run"))
        elif kind != "infra" and failed:
            real.append(job)
        else:
            reasons.append(reason)
    if replaced and not real:
        return [], [], reasons + ["a newer push cancelled part of this run: the newer run decides"]
    real += lost_jobs
    if aggregates and parts_all_passed and count_lost:
        # Its own check failed (for example the Mac shards' test count), not a part.
        return aggregates, [], reasons
    return real, aggregates, reasons


def _subject(commit):
    """The first line of a commit message as a code span, where `@name` and `#1` do nothing."""
    first = ((commit.get("commit") or {}).get("message") or "").split("\n", 1)[0]
    text = "".join(c for c in first if c.isprintable()).replace("`", "'").strip()
    if len(text) > MAX_SUBJECT:
        # Keep a squash merge's trailing `(#N)`: the revert line refers to it.
        number = PR_SUFFIX.search(text)
        suffix = number.group(0) if number else ""
        text = text[:MAX_SUBJECT - len(suffix)] + suffix
    return "`%s` `%s`" % (str(commit.get("sha") or "")[:8], text or "(no subject)")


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
    out += [
        "- %s: %s%s" % (j.get("name"), j.get("html_url"), " (%s)" % j["note"] if j.get("note") else "")
        for j in real
    ]
    out += ["- %s: %s (follows its parts)" % (j.get("name"), j.get("html_url")) for j in following]
    if run.get("conclusion") == "cancelled":
        out += ["", "The run was cancelled, so other checks may not have finished."]
    out += [""] + range_lines(repo, kind, head, green, comparison)
    out += [
        "",
        "To reproduce: `gh run view %d --log-failed` for the logs, and `make ci-remote` on a branch for a fresh run." % run["id"],
        "To undo a change: `gh pr revert <PR number>` (the number ends each subject above), then merge that PR; "
        "it needs no macOS runner, and the next green %s closes this issue (docs/ci.md)." % KIND_NAMES[kind],
    ]
    return "\n".join(out)


# ---------------------------------------------------------------------------
# I/O
# ---------------------------------------------------------------------------

def open_issues(call, base, title):
    """The numbers, ascending, of the open issues this workflow opened with exactly this title. Pull requests
    are not issues. `creator` only narrows the listing; the author check on each item is what counts."""
    query = "state=open&creator=%s&per_page=100" % urllib.parse.quote(ISSUE_AUTHOR)
    numbers = set()
    for page in range(1, MAX_ISSUE_PAGES + 1):
        items = call("GET", "%s/issues?%s&page=%d" % (base, query, page))
        numbers.update(
            item["number"] for item in items
            if item.get("title") == title
            and (item.get("user") or {}).get("login") == ISSUE_AUTHOR
            and "pull_request" not in item
        )
        if len(items) < 100:
            break
    return sorted(numbers)


def keep_and_close(own, numbers):
    """(keep, close): the issue that carries the report (the lowest), and this job's `own` new issue when it
    is not that one. Each job closes only its own issue, so the lowest always survives."""
    keep = min([own, *numbers])
    return keep, None if keep == own else own


def comment(call, base, number, body):
    call("POST", "%s/issues/%d/comments" % (base, number), {"body": body})


def close(call, base, number, state_reason):
    call("PATCH", "%s/issues/%d" % (base, number), {"state": "closed", "state_reason": state_reason})


def open_issue(call, base, title, body, owner):
    """Open an issue assigned to `owner`, and settle a duplicate that another job opened meanwhile."""
    issue = {"title": title, "body": body}
    try:
        own = call("POST", "%s/issues" % base, dict(issue, assignees=[owner]))["number"]
    except urllib.error.HTTPError as exc:
        # Only a refusal is retried: after a 5xx or a timeout the issue may already exist.
        if not 400 <= exc.code < 500:
            raise
        print("could not open the issue assigned to the owner (%s); trying unassigned" % exc, file=sys.stderr)
        own = call("POST", "%s/issues" % base, issue)["number"]
    # Alerts of different runs can run at once, so another job may have opened one meanwhile.
    keep, duplicate = keep_and_close(own, open_issues(call, base, title))
    if duplicate is not None:
        comment(call, base, keep, body)
        comment(call, base, duplicate, "Duplicate of #%d" % keep)
        close(call, base, duplicate, "not_planned")


def report(call, base, title, body, numbers, owner):
    """Put a red run's report on the lowest open issue, opening one if there is none."""
    if numbers:
        comment(call, base, numbers[0], body)
        return
    open_issue(call, base, title, body, owner)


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
    parser.add_argument("--replay", action="store_true")
    args = parser.parse_args(argv)
    dry_run = args.dry_run or os.environ.get("ALERT_DRY_RUN") == "true"
    replay = args.replay or os.environ.get("ALERT_REPLAY") == "true"
    if replay and not dry_run:
        parser.error("replay is accepted only with a dry run")
    call = main_runs.api(os.environ["GITHUB_TOKEN"]) if api is None else api
    base = "/repos/%s" % args.repo
    run = call("GET", "%s/actions/runs/%d" % (base, args.run_id))

    kind = main_runs.kind_of(run)
    if kind is None:
        print("not a main run: nothing to do")
        return 0
    conclusion = run.get("conclusion")
    if conclusion not in ("success", "failure", "cancelled"):
        print("the %s concluded %s: nothing to do" % (KIND_NAMES[kind], conclusion))
        return 0
    if not replay:
        newest = main_runs.newest_finished(call, args.repo, kind)
        if newest is not None and newest["id"] > run["id"]:
            print("stale: the newer %s %d has finished and decides" % (KIND_NAMES[kind], newest["id"]))
            return 0

    title = TITLES[kind]
    if conclusion == "success":
        numbers = open_issues(call, base, title)
        if not numbers:
            print("green, and no open issue")
            return 0
        for number in numbers:
            print("green: closing issue #%d" % number)
            if not dry_run:
                comment(call, base, number, "Green again at %s: %s" % (run["head_sha"], run.get("html_url")))
                close(call, base, number, "completed")
        return 0

    jobs = call("GET", "%s/actions/runs/%d/jobs?filter=latest&per_page=100" % (base, args.run_id))["jobs"]
    annotations = {
        job["id"]: call("GET", "%s/check-runs/%d/annotations?per_page=100" % (base, job["id"]))
        for job in jobs
        if job.get("conclusion") not in lost.PASSING
    }
    cancelled = conclusion == "cancelled"
    count_lost = not cancelled or (
        lost_mac_job(jobs, annotations)
        and not any(annotated(j, annotations, lost.HUMAN_CANCEL) for j in jobs)
    )
    if lost.decide(run, jobs, annotations)[0]:
        print("every failure is a lost macOS runner: the lost-runner re-run handles it")
        return 0
    real, following, reasons = sort_failures(jobs, annotations, count_lost=count_lost)
    if not real and cancelled:
        print("the %s concluded cancelled, not by a lost macOS job: nothing to do" % KIND_NAMES[kind])
        return 0
    if not real:
        print("no real failure, so no issue:")
        for reason in reasons:
            print("  " + reason)
        return 0

    green = main_runs.newest_green(call, args.repo, kind, before_id=run["id"], max_pages=1)
    comparison = compare(call, base, green, run["head_sha"]) if green else None
    body = failure_body(args.repo, kind, run, real, following, green, comparison)
    numbers = open_issues(call, base, title)
    action = "comment on issue #%d" % numbers[0] if numbers else "open an issue"
    print("%s: %s\n\n%s" % (action, title, body))
    if not dry_run:
        report(call, base, title, body, numbers, args.repo.split("/", 1)[0])
    return 0


if __name__ == "__main__":
    sys.exit(main())
