#!/usr/bin/env python3
"""Keep one GitHub issue open while merges to `main` have gone 8 hours without a green run.

    python3 -I scripts/ci_main_unverified.py --repo OWNER/NAME [--dry-run]

Called by .github/workflows/ci-main-unverified.yml hourly and when a `CI` run of `main` completes.
`main` is where the macOS checks run, and a run that is starved, replaced or cancelled fails nothing,
so scripts/ci_main_alert.py can stay silent. This check does not ask why runs did not finish: it reads
the history and finds the oldest merge that no green run includes.

A run verifies `main` when it is a push run or scheduled full run (scripts/ci_main_runs.py) that
completed with `success`; it covers every merge up to its head. Once the oldest merge outside the newest
green run is STALE_HOURS old, an issue is opened and assigned to the repository owner, or the open one's
body is updated. Once nothing is that old, it is closed.

`--dry-run` (or ALERT_DRY_RUN=true) writes nothing. An API error exits non-zero and writes nothing: it
is never read as "verified". docs/ci.md, "The unverified-main issue". Standard library only;
Python 3.9+.
"""

import argparse
import collections
import datetime
import importlib.util
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
TITLE = "main has had no green run for 8 hours (macOS checks unverified)"
# The newest green push runs took 2.0 to 4.8 hours. A starved attempt takes about 3 hours and its
# automatic re-run about 3 more, so 8 lets the normal recovery finish first.
STALE_HOURS = 8
HISTORY_PAGES = 2
KINDS = ("push", "full")
FORCE_FULL_RUN = "gh workflow run ci-scheduled-full.yml -f force=true"

# `verified` is the newest green run or None; `since` is when the oldest unverified merge was made, or
# None when nothing is unverified.
State = collections.namedtuple("State", "verified since overdue")


def _load(filename):
    """A sibling script, imported by path (`-I` keeps the script's directory off sys.path)."""
    spec = importlib.util.spec_from_file_location(filename[:-3], os.path.join(HERE, filename))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


alert = _load("ci_main_alert.py")
main_runs = alert.main_runs
lost = alert.lost


# ---------------------------------------------------------------------------
# Pure parts
# ---------------------------------------------------------------------------

def parse_time(stamp):
    """GitHub's `2026-12-27T00:00:00Z`. Not `fromisoformat`: Python 3.9 rejects the `Z`."""
    return datetime.datetime.strptime(stamp, "%Y-%m-%dT%H:%M:%S%z")


def utc(moment):
    return moment.astimezone(datetime.timezone.utc).strftime("%Y-%m-%d %H:%M UTC")


def _created(run):
    return parse_time(run["created_at"])


def evaluate(push_runs, full_runs, head, now):
    """The State of `main`, from the runs read and its head commit (as `GET /commits/main` returns it)."""
    green = [r for r in push_runs + full_runs if r.get("status") == "completed" and r.get("conclusion") == "success"]
    # By creation, not finish: a merge made while a run was going is not in it.
    verified = max(green, key=_created, default=None)
    committed = parse_time(head["commit"]["committer"]["date"])
    if verified is None:
        since = min(map(_created, push_runs), default=committed)
    elif head["sha"] == verified["head_sha"]:
        since = None
    else:
        start = _created(verified)
        later = [r for r in push_runs if _created(r) > start and r["head_sha"] != verified["head_sha"]]
        times = [_created(r) for r in later]
        if all(r["head_sha"] != head["sha"] for r in later):
            # A head with no push run of its own, for example `[skip ci]`.
            times.append(max(committed, start))
        since = min(times)
    overdue = since is not None and now - since >= datetime.timedelta(hours=STALE_HOURS)
    return State(verified, since, overdue)


def _verified_line(run):
    kind = alert.KIND_NAMES[main_runs.kind_of(run)]
    return "Last verified: %s, by the %s created %s: %s" % (
        run["head_sha"], kind, utc(_created(run)), run.get("html_url"))


def _count_line(label, runs, since):
    recent = [r for r in runs if _created(r) >= since]
    done = [r for r in recent if r.get("status") == "completed"]
    failed = sum(r.get("conclusion") in alert.FAILED for r in done)
    cancelled = sum(r.get("conclusion") == "cancelled" for r in done)
    return "- %s: %d failed, %d cancelled, %d unfinished" % (label, failed, cancelled, len(recent) - len(done))


def issue_body(repo, state, head_sha, push_runs, full_runs):
    """The body of an overdue State. Plain text that mentions nobody."""
    out = [
        "A merge to `main` is at least %d hours old and no green run includes it, so its macOS checks are "
        "unverified." % STALE_HOURS,
        "",
    ]
    if state.verified is None:
        out += [
            "Last verified: no green run was found in the last %d runs of each kind."
            % (HISTORY_PAGES * main_runs.PER_PAGE),
            "Unverified at least since: %s" % utc(state.since),
            "Head of `main`: %s" % head_sha,
        ]
    else:
        out += [
            _verified_line(state.verified),
            "Unverified since: %s" % utc(state.since),
            "Head of `main`: %s" % head_sha,
            "https://github.com/%s/compare/%s...%s" % (repo, state.verified["head_sha"], head_sha),
        ]
    out += [
        "",
        "Runs since then:",
        _count_line("push runs", push_runs, state.since),
        _count_line("scheduled full runs", full_runs, state.since),
        "",
        "A failed run does not count as verified; its own red-main issue has the details.",
        "What to do: run `%s`, and check whether a run is stuck waiting for a macOS runner." % FORCE_FULL_RUN,
        "This issue closes itself after the next green run that leaves nothing %d hours old." % STALE_HOURS,
    ]
    return "\n".join(out)


# ---------------------------------------------------------------------------
# I/O
# ---------------------------------------------------------------------------

def main(argv=None, api=None, now=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--repo", required=True, type=lost._repo)
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args(argv)
    dry_run = args.dry_run or os.environ.get("ALERT_DRY_RUN") == "true"
    call = main_runs.api(os.environ["GITHUB_TOKEN"]) if api is None else api
    now = now or datetime.datetime.now(datetime.timezone.utc)
    base = "/repos/%s" % args.repo

    # Everything is read before anything is written, so an API error leaves the issues as they were.
    push_runs, full_runs = (list(main_runs._runs(call, args.repo, kind, HISTORY_PAGES)) for kind in KINDS)
    head = call("GET", "%s/commits/main" % base)
    numbers = alert.open_issues(call, base, TITLE)
    state = evaluate(push_runs, full_runs, head, now)

    verified = state.verified
    print(_verified_line(verified) if verified else "no green run in the history read")
    print("unverified since %s" % utc(state.since) if state.since else "nothing is unverified")

    if state.overdue:
        body = issue_body(args.repo, state, head["sha"], push_runs, full_runs)
        action = "update issue #%d" % numbers[0] if numbers else "open an issue"
        print("%s%s: %s\n\n%s" % ("would " if dry_run else "", action, TITLE, body))
        if dry_run:
            return 0
        if numbers:
            # The body only, with no comment: an hourly check must not notify every hour.
            call("PATCH", "%s/issues/%d" % (base, numbers[0]), {"body": body})
        else:
            alert.open_issue(call, base, TITLE, body, args.repo.split("/", 1)[0])
        return 0

    if numbers and verified is None:
        print("with no green run to point to, the open issue stays")
        return 0
    for number in numbers:
        print("%sclose issue #%d" % ("would " if dry_run else "", number))
        if not dry_run:
            alert.comment(call, base, number, "No merge is %d hours unverified any more.\n\n%s"
                          % (STALE_HOURS, _verified_line(verified)))
            alert.close(call, base, number, "completed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
