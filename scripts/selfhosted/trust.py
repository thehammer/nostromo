#!/usr/bin/env python3
"""Trust rules for the self-hosted macOS pool: the one place they are written down.

Two callers, one set of rules (docs/self-hosted-runners.md, "The security model"):

* `scripts/ci_mac_runner.py decide`, in the `changes` job of `ci.yml`, routes a run to the pool
  only when `decide()` says so. That is a convenience: a fork PR's workflow file comes from the
  fork, so routing in the repo is not a security boundary.
* The in-VM job-started hook (`trust.py hook`, installed root-owned in the image at prep time
  from `main`) is the boundary. The runner runs it before any job step; a non-zero exit fails
  the job. It refuses everything `trusted_event()` refuses, any other repository and any
  workflow but `ci.yml`, and it fails closed on a missing or unreadable event file.

Standard library only; Python 3.9 (the CLT `/usr/bin/python3` in the VM and on the host).

    trust.py hook --expected-repo OWNER/NAME     (reads GITHUB_* from the environment)
"""

import argparse
import json
import os
import re
import sys

LABEL = "nostromo-macos-vm"
DEPENDABOT = "dependabot[bot]"
MAIN_REF = "refs/heads/main"
WORKFLOW_FILE = ".github/workflows/ci.yml"
HEARTBEAT_PREFIX = "SELF_HOSTED_MACOS_HB_"
HEARTBEAT_MAX_AGE_S = 600
# Its job counts are trusted for less long (it is written every 60 s): a host that died right after
# saying "idle" would otherwise switch the saturation limit off for ten minutes.
COUNTS_MAX_AGE_S = 180
# A heartbeat stamped further ahead than this is a broken clock, not a fresh host.
HEARTBEAT_MAX_SKEW_S = 120
# Apple's macOS licence: two extra macOS copies in VMs per Mac.
MAX_SLOTS_PER_HOST = 2
# Busy + planned self-hosted jobs may be at most this many times the pool's capacity.
QUEUE_FACTOR = 2

GROUPS = ("pymac", "mac", "rest")
TIERS = {
    "off": frozenset(),
    "pilot": frozenset({"pymac"}),
    "shards": frozenset({"pymac", "mac"}),
    "all": frozenset({"pymac", "mac", "rest"}),
}
# Human names for the routing log, one per group.
GROUP_NAMES = {
    "pymac": "python-tooling-macos",
    "mac": "Mac tests shards",
    "rest": "other macOS jobs",
}

_REPO = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$")
_HOST_ID = re.compile(r"^[A-Z0-9_]{1,32}$")
# "<epoch> <slots> <running> <queued>", or "<epoch> <slots> <running>" when the host has not just read
# the whole queue. "<epoch> <slots>" is still read.
_HEARTBEAT = re.compile(r"^([0-9]{1,12}) ([0-9]{1,3})(?: ([0-9]{1,3})(?: ([0-9]{1,5}))?)?$")


# ---------------------------------------------------------------------------
# Trigger
# ---------------------------------------------------------------------------

def trusted_event(event_name, ref, repo, head_repo, actor, pr_author):
    """(trusted, reason) for a run's trigger. Only three shapes are trusted:

    * `push` to `refs/heads/main`;
    * `workflow_dispatch` (only users with write access can dispatch);
    * `pull_request` from a branch of this repository, opened and triggered by someone other
      than Dependabot.

    Everything else (`pull_request_target`, `merge_group`, `schedule`, `workflow_run`,
    `issue_comment`, an unknown event, a fork) is not.
    """
    if not repo or not _REPO.match(str(repo)):
        return False, "repository %r is not OWNER/NAME" % (repo,)
    if actor == DEPENDABOT:
        return False, "the actor is Dependabot"
    if event_name == "push":
        if ref != MAIN_REF:
            return False, "push to %r, not %s" % (ref, MAIN_REF)
        return True, "push to main"
    if event_name == "workflow_dispatch":
        return True, "manual dispatch"
    if event_name == "pull_request":
        if not head_repo or head_repo != repo:
            return False, "pull request from %r, not from %s (a fork)" % (head_repo, repo)
        if pr_author == DEPENDABOT:
            return False, "the pull request author is Dependabot"
        if not pr_author:
            return False, "the pull request has no author"
        return True, "pull request from a branch of %s" % repo
    return False, "event %r is not push, workflow_dispatch or pull_request" % (event_name,)


# ---------------------------------------------------------------------------
# Tier and pool
# ---------------------------------------------------------------------------

def tier_groups(tier):
    """The job groups a tier routes to the pool. Unset, empty or unknown is `off`."""
    return set(TIERS.get(tier if isinstance(tier, str) else "", TIERS["off"]))


def _vars(vars_json):
    if isinstance(vars_json, dict):
        return vars_json
    try:
        data = json.loads(vars_json or "{}")
    except (TypeError, ValueError):
        return {}
    return data if isinstance(data, dict) else {}


def _heartbeats(vars_json, now):
    """[(host_id, slots, age_s, fresh, counts)]; `counts` is (running, queued), with `queued` None when
    the host did not say, or None without counts or when the heartbeat is not recent (whatever its
    slots)."""
    out = []
    for name, value in sorted(_vars(vars_json).items()):
        if not isinstance(name, str) or not name.startswith(HEARTBEAT_PREFIX):
            continue
        host = name[len(HEARTBEAT_PREFIX):]
        m = _HEARTBEAT.match(value) if isinstance(value, str) else None
        if not _HOST_ID.match(host) or m is None:
            out.append((host, 0, None, False, None))
            continue
        stamp, slots = int(m.group(1)), int(m.group(2))
        age = now - stamp
        recent = -HEARTBEAT_MAX_SKEW_S <= age <= HEARTBEAT_MAX_AGE_S and slots <= MAX_SLOTS_PER_HOST
        fresh = recent and slots > 0
        counts = None
        if recent and m.group(3) is not None:
            counts = (int(m.group(3)), None if m.group(4) is None else int(m.group(4)))
        out.append((host, slots if fresh else 0, age, fresh, counts))
    return out


def heartbeats(vars_json, now):
    """[(host_id, slots, age_s, fresh)] for every heartbeat variable, valid or not
    (an invalid one is listed with slots 0 and fresh False)."""
    return [beat[:4] for beat in _heartbeats(vars_json, now)]


def heartbeat_busy(vars_json, now):
    """Queued or running pool jobs according to the fresh heartbeats, or None when they cannot say
    (no fresh host, or one without both counts or with counts over COUNTS_MAX_AGE_S old). `running` is each
    host's own, so it adds up; `queued` is the whole pool's queue as each host saw it, so the largest
    one counts."""
    counts = [c if age <= COUNTS_MAX_AGE_S else None
              for _host, _slots, age, fresh, c in _heartbeats(vars_json, now) if fresh]
    if not counts or any(c is None or c[1] is None for c in counts):
        return None
    return sum(running for running, _queued in counts) + max(queued for _running, queued in counts)


def pool_working(vars_json, now):
    """Whether some host is running a job now, even one that offers no slots at the moment (paused, or
    over a guard's limit, which its own VMs can cause)."""
    return any(c is not None and c[0] > 0 for _host, _slots, _age, _fresh, c in _heartbeats(vars_json, now))


def pool_capacity(vars_json, now):
    """Sum of the slots of every fresh heartbeat (at most 600 s old, 1-2 slots). A missing, stale,
    zero or malformed heartbeat adds nothing."""
    return sum(slots for _host, slots, _age, fresh in heartbeats(vars_json, now) if fresh)


def planned_jobs(groups, gates):
    """How many self-hosted jobs this run would create for `groups`, given the path gates
    (`gates[name]` true when that group's steps will run; a false gate runs on Linux)."""
    g = {k: bool(gates.get(k)) for k in ("mac", "kit", "ios", "pymac", "rsmac", "bundle")}
    per_group = {
        "pymac": 1 if g["pymac"] else 0,
        "mac": 3 if g["mac"] else 0,  # three shards
        # mac-bundle-check (bundle), swift-tests-kit (kit), iOS and tvOS (ios), rust-macos (rsmac)
        "rest": int(g["bundle"]) + int(g["kit"]) + 2 * int(g["ios"]) + int(g["rsmac"]),
    }
    return sum(per_group[x] for x in groups)


def decide(event, tier, vars_json, gates, count_busy, now):
    """{group: (self_hosted, reason)} for the three groups `pymac`, `mac`, `rest`.

    `event` holds the keyword arguments of `trusted_event`; `count_busy()` returns the number of
    queued or running jobs on the pool's label (it may raise: any error means hosted). The
    answer is all-or-nothing per run: every group in the tier goes self-hosted, or none does.
    """
    groups = tier_groups(tier)
    out = {g: (False, "not in tier %r" % (tier if tier in TIERS else "off")) for g in GROUPS}
    if not groups:
        return out

    def every(reason):
        return {g: (False, reason) if g in groups else out[g] for g in GROUPS}

    ok, why = trusted_event(**event)
    if not ok:
        return every("untrusted trigger: " + why)
    capacity = pool_capacity(vars_json, now)
    if capacity <= 0:
        return every("no fresh heartbeat with free slots (pool down, paused or stopped)")
    planned = planned_jobs(groups, gates)
    if planned == 0:
        return every("no job of the tier runs on macOS in this run")
    try:
        busy = int(count_busy())
    except Exception as exc:  # noqa: BLE001 - any failure routes hosted
        return every("could not count busy pool jobs (%s)" % type(exc).__name__)
    if busy < 0:
        return every("could not count busy pool jobs (negative)")
    if busy + planned > QUEUE_FACTOR * capacity:
        return every("pool saturated: %d busy + %d planned > %d x %d slots"
                     % (busy, planned, QUEUE_FACTOR, capacity))
    reason = "%s; %d busy + %d planned <= %d x %d slots" % (why, busy, planned, QUEUE_FACTOR, capacity)
    return {g: (True, reason) if g in groups else out[g] for g in GROUPS}


# ---------------------------------------------------------------------------
# In-VM job-started hook
# ---------------------------------------------------------------------------

def _get(data, *keys):
    for k in keys:
        if not isinstance(data, dict):
            return None
        data = data.get(k)
    return data


def hook_main(env, event_json, expected_repo):
    """Exit code for the runner's job-started hook: 0 accepts the job, 1 refuses it.

    `env` is the job's environment as the runner set it (`GITHUB_REPOSITORY`,
    `GITHUB_WORKFLOW_REF`, `GITHUB_EVENT_NAME`, `GITHUB_REF`, `GITHUB_ACTOR`); `event_json` is
    the text of the file at `GITHUB_EVENT_PATH`, or None when it is missing. Prints one line.
    Fails closed: anything missing or unreadable refuses the job.
    """
    def refuse(reason):
        sys.stderr.write("nostromo-ci: refusing this job: %s\n" % reason)
        return 1

    if not expected_repo or not _REPO.match(expected_repo):
        return refuse("the image has no valid expected repository")
    repo = env.get("GITHUB_REPOSITORY") or ""
    if repo != expected_repo:
        return refuse("repository %r is not %r" % (repo, expected_repo))
    workflow_ref = env.get("GITHUB_WORKFLOW_REF") or ""
    if not workflow_ref.startswith("%s/%s@" % (expected_repo, WORKFLOW_FILE)):
        return refuse("workflow %r is not %s" % (workflow_ref, WORKFLOW_FILE))
    if event_json is None:
        return refuse("no event file (GITHUB_EVENT_PATH)")
    try:
        event = json.loads(event_json)
    except ValueError:
        return refuse("the event file is not valid JSON")
    if not isinstance(event, dict):
        return refuse("the event file is not a JSON object")
    if _get(event, "repository", "full_name") != expected_repo:
        return refuse("the event's repository is %r" % (_get(event, "repository", "full_name"),))
    event_name = env.get("GITHUB_EVENT_NAME") or ""
    ref = env.get("GITHUB_REF") or ""
    if event_name == "push" and event.get("ref") != ref:
        return refuse("the event's ref %r does not match GITHUB_REF %r" % (event.get("ref"), ref))
    sender = _get(event, "sender", "login")
    if sender == DEPENDABOT:
        return refuse("the event's sender is Dependabot")
    pr = event.get("pull_request") if event_name == "pull_request" else None
    if event_name == "pull_request" and not isinstance(pr, dict):
        return refuse("a pull_request event with no pull request")
    ok, why = trusted_event(
        event_name=event_name,
        ref=ref,
        repo=repo,
        head_repo=_get(pr, "head", "repo", "full_name") if pr else None,
        actor=env.get("GITHUB_ACTOR") or "",
        pr_author=_get(pr, "user", "login") if pr else None,
    )
    if not ok:
        return refuse(why)
    sys.stderr.write("nostromo-ci: job accepted (%s)\n" % why)
    return 0


def _read_event(path):
    if not path:
        return None
    try:
        with open(path, "r", encoding="utf-8") as f:
            return f.read()
    except (OSError, UnicodeDecodeError):
        return None


def main(argv=None):
    parser = argparse.ArgumentParser(description="Self-hosted pool trust rules.")
    sub = parser.add_subparsers(dest="cmd")
    hook = sub.add_parser("hook", help="the in-VM job-started hook")
    hook.add_argument("--expected-repo", required=True)
    args = parser.parse_args(argv)
    if args.cmd != "hook":
        parser.print_usage(sys.stderr)
        return 2
    env = dict(os.environ)
    return hook_main(env, _read_event(env.get("GITHUB_EVENT_PATH")), args.expected_repo.strip())


if __name__ == "__main__":
    sys.exit(main())
