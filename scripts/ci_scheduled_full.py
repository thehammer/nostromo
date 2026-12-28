#!/usr/bin/env python3
"""Dispatch a full run of `ci.yml` on `main` when one is due.

    python3 -I scripts/ci_scheduled_full.py --repo OWNER/NAME [--dry-run]

Called by .github/workflows/ci-scheduled-full.yml. A push to `main` runs only the job groups that its
changes can affect; the full run verifies everything that was skipped. The rules:

* every 4 hours: only if `main` moved since the last full run that finished;
* nightly: always, so a flaky or environment failure shows up even when nothing merged;
* neither while a full run is queued or running;
* by hand: as every 4 hours, or always with `force`.

The only thing it ever writes is one dispatch: `ci.yml`, `main`, `only=all`. Environment: EVENT_NAME,
SCHEDULE (the cron line that fired), FORCE, GITHUB_TOKEN, GITHUB_STEP_SUMMARY. Standard library only;
Python 3.9+.
"""

import argparse
import importlib.util
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
# The two `cron:` lines of ci-scheduled-full.yml (tests/ci_policy/test_ci_scheduled_full.py keeps them equal).
EVERY_4H_CRON = "23 */4 * * *"
NIGHTLY_CRON = "13 10 * * *"
_REPO = re.compile(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+")


def _load(filename):
    """A sibling script, imported by path (`-I` keeps the script's directory off sys.path)."""
    spec = importlib.util.spec_from_file_location(filename[:-3], os.path.join(HERE, filename))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


main_runs = _load("ci_main_runs.py")


def decide(event_name, schedule, force, main_sha, active_runs, last_run):
    """(dispatch, reason). Pure: `active_runs` and `last_run` are run JSON already fetched."""
    manual = event_name == "workflow_dispatch"
    if not manual and event_name != "schedule":
        return False, "unknown event %r" % event_name
    if not manual and schedule not in (EVERY_4H_CRON, NIGHTLY_CRON):
        return False, "unknown schedule %r" % schedule
    if manual and force:
        return True, "forced by hand"
    if active_runs:
        return False, "full run %s is still %s" % (active_runs[0].get("id"), active_runs[0].get("status"))
    if not manual and schedule == NIGHTLY_CRON:
        return True, "nightly full run"
    if last_run is None:
        return True, "no finished full run yet"
    if last_run.get("head_sha") == main_sha:
        return False, "main has not moved since full run %s (%s)" % (last_run.get("id"), main_sha)
    return True, "main moved from %s to %s since the last full run" % (last_run.get("head_sha"), main_sha)


def _repo(value):
    if not _REPO.fullmatch(value):
        raise argparse.ArgumentTypeError("repo must be OWNER/NAME")
    return value


def main(argv=None, env=None, api=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--repo", required=True, type=_repo)
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args(argv)
    env = os.environ if env is None else env
    call = main_runs.api(env["GITHUB_TOKEN"]) if api is None else api
    # Active runs first: a run that finishes between the two calls is then seen as active, never missed.
    active = main_runs.full_runs_active(call, args.repo)
    last = main_runs.newest_finished(call, args.repo, "full")
    main_sha = call("GET", "/repos/%s/commits/%s" % (args.repo, main_runs.MAIN))["sha"]
    dispatch, reason = decide(env.get("EVENT_NAME") or "workflow_dispatch", env.get("SCHEDULE", ""),
                              env.get("FORCE") == "true", main_sha, active, last)
    if dispatch and not args.dry_run:
        call("POST", "/repos/%s/actions/workflows/%s/dispatches" % (args.repo, main_runs.CI_WORKFLOW),
             {"ref": main_runs.MAIN, "inputs": {"only": "all"}})
    verb = ("would dispatch" if args.dry_run else "dispatched") if dispatch else "skipped"
    line = "%s: %s" % (verb, reason)
    print(line)
    if env.get("GITHUB_STEP_SUMMARY"):
        with open(env["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as f:
            f.write(line + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
