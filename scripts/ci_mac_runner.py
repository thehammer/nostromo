#!/usr/bin/env python3
"""Choose the macOS runner pool for one `CI` run: self-hosted VMs or GitHub-hosted `macos-26`.

    python3 -I scripts/ci_mac_runner.py decide

Called by the "Choose macOS runner pool" step of the `changes` job in .github/workflows/ci.yml.
Every input comes from the environment (the step passes them through `env:`):

    EVENT_NAME REF REPO HEAD_REPO ACTOR PR_AUTHOR   the trigger (scripts/selfhosted/trust.py)
    TIER                                            vars.SELF_HOSTED_MACOS: off|pilot|shards|all
    VARS_JSON                                       toJSON(vars): the pool's heartbeat variables
    MAC KIT IOS PYMAC RSMAC BUNDLE                  the path gates from the `classify` step
    GH_TOKEN                                        the run's own token (actions: read)
    GITHUB_RUN_ID GITHUB_API_URL                    set by the runner

Writes exactly three lines to stdout, `sh_pymac=`, `sh_mac=`, `sh_rest=`, each `true` or `false`,
and one human line per group to stderr. The rules live in scripts/selfhosted/trust.py; this file
only reads the environment and counts the pool's busy jobs. The counts come from the heartbeats, with
no API call, when every fresh one has recent ones; otherwise from the API, with a 15 s deadline and at
most 16 calls. Any error means hosted. Standard library only; Python 3.9+.
"""

import importlib.util
import json
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
TRUST_PATH = os.path.join(HERE, "selfhosted", "trust.py")
OUTPUT_KEYS = (("pymac", "sh_pymac"), ("mac", "sh_mac"), ("rest", "sh_rest"))
DEADLINE_S = 15.0
MAX_CALLS = 16
# Run statuses that can still hold a queued or running job.
ACTIVE_RUN_STATUSES = frozenset({"queued", "in_progress", "waiting", "requested", "pending"})
BUSY_JOB_STATUSES = frozenset({"queued", "in_progress", "waiting", "pending"})
WORKFLOW_FILE = "ci.yml"


def load_trust():
    """scripts/selfhosted/trust.py, imported by path (`-I` keeps the script's directory off sys.path)."""
    spec = importlib.util.spec_from_file_location("nostromo_selfhosted_trust", TRUST_PATH)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class ApiError(Exception):
    pass


def urllib_transport(method, url, headers, timeout):
    """(status, body bytes). HTTP errors are returned, not raised; network errors raise."""
    req = urllib.request.Request(url, method=method, headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as exc:
        return exc.code, b""


class Api:
    """A GET-only GitHub client with a total deadline and a call cap. Every failure is ApiError."""

    def __init__(self, base, token, transport=urllib_transport, clock=time.monotonic,
                 deadline_s=DEADLINE_S, max_calls=MAX_CALLS):
        self.base = base.rstrip("/")
        self.token = token
        self.transport = transport
        self.clock = clock
        self.deadline = clock() + deadline_s
        self.max_calls = max_calls
        self.calls = 0

    def get(self, path):
        if self.calls >= self.max_calls:
            raise ApiError("call cap of %d reached" % self.max_calls)
        remaining = self.deadline - self.clock()
        if remaining <= 0:
            raise ApiError("deadline passed")
        self.calls += 1
        headers = {"Accept": "application/vnd.github+json", "X-GitHub-Api-Version": "2022-11-28"}
        if self.token:
            headers["Authorization"] = "Bearer " + self.token
        try:
            status, body = self.transport("GET", self.base + path, headers, remaining)
        except Exception as exc:  # noqa: BLE001 - timeouts, resets, DNS: all hosted
            raise ApiError("request failed (%s)" % type(exc).__name__)
        if self.clock() > self.deadline:
            raise ApiError("deadline passed")
        if not 200 <= status < 300:
            raise ApiError("HTTP %s" % status)
        try:
            return json.loads(body)
        except (TypeError, ValueError):
            raise ApiError("response is not JSON")


def count_busy(api, repo, label, own_run_id=None):
    """Jobs on `label` that are queued or running, across the active runs of `ci.yml`.

    One call lists the newest runs; one call per active run (other than this one) lists its jobs.
    More active runs than the call cap allows is an error, never an undercount.
    """
    query = urllib.parse.urlencode({"per_page": 100})
    runs = api.get("/repos/%s/actions/workflows/%s/runs?%s" % (repo, WORKFLOW_FILE, query))
    if not isinstance(runs, dict) or not isinstance(runs.get("workflow_runs"), list):
        raise ApiError("unexpected runs response")
    active = [
        r for r in runs["workflow_runs"]
        if isinstance(r, dict) and r.get("status") in ACTIVE_RUN_STATUSES
        and str(r.get("id")) != str(own_run_id)
    ]
    busy = 0
    for run in active:
        jobs = api.get("/repos/%s/actions/runs/%d/jobs?filter=latest&per_page=100" % (repo, int(run["id"])))
        if not isinstance(jobs, dict) or not isinstance(jobs.get("jobs"), list):
            raise ApiError("unexpected jobs response")
        busy += sum(
            1 for j in jobs["jobs"]
            if isinstance(j, dict) and label in (j.get("labels") or ()) and j.get("status") in BUSY_JOB_STATUSES
        )
    return busy


def _gate(env, name):
    return env.get(name) == "true"


def decide_from_env(env, transport=urllib_transport, clock=time.monotonic, now=None, err=sys.stderr):
    """[(output key, bool)] in output order, with the reasons written to `err`."""
    trust = load_trust()
    now = int(time.time()) if now is None else now
    event = {
        "event_name": env.get("EVENT_NAME", ""),
        "ref": env.get("REF", ""),
        "repo": env.get("REPO", ""),
        "head_repo": env.get("HEAD_REPO", ""),
        "actor": env.get("ACTOR", ""),
        "pr_author": env.get("PR_AUTHOR", ""),
    }
    gates = {k: _gate(env, k.upper()) for k in ("mac", "kit", "ios", "pymac", "rsmac", "bundle")}
    vars_json = env.get("VARS_JSON", "")
    hosts = trust.heartbeats(vars_json, now)
    err.write("heartbeat variables seen: %d (%s)\n" % (
        len(hosts), ", ".join("%s=%s" % (h, "fresh %d slot(s)" % s if f else "stale/invalid")
                              for h, s, _a, f in hosts) or "none"))

    def busy():
        count = trust.heartbeat_busy(vars_json, now)
        if count is not None:
            fresh = sum(1 for _h, _s, _a, f in hosts if f)
            err.write("busy pool jobs: %d (from %d heartbeat%s)\n" % (count, fresh, "" if fresh == 1 else "s"))
            return count
        err.write("busy pool jobs: from the API (a heartbeat has no recent counts)\n")
        api = Api(env.get("GITHUB_API_URL") or "https://api.github.com", env.get("GH_TOKEN", ""),
                  transport=transport, clock=clock)
        return count_busy(api, event["repo"], trust.LABEL, env.get("GITHUB_RUN_ID"))

    try:
        verdict = trust.decide(event, env.get("TIER", ""), vars_json, gates, busy, now)
    except Exception as exc:  # noqa: BLE001 - never fail the job; hosted
        verdict = {g: (False, "routing error (%s)" % type(exc).__name__) for g in trust.GROUPS}
    out = []
    for group, key in OUTPUT_KEYS:
        on, reason = verdict.get(group, (False, "no verdict"))
        err.write("%s: %s (%s)\n" % (trust.GROUP_NAMES[group], "self-hosted" if on else "hosted", reason))
        out.append((key, bool(on)))
    return out


def main(argv=None, env=None, out=sys.stdout, err=sys.stderr, **kwargs):
    argv = sys.argv[1:] if argv is None else argv
    if argv != ["decide"]:
        err.write("usage: ci_mac_runner.py decide\n")
        return 2
    try:
        lines = decide_from_env(os.environ if env is None else env, err=err, **kwargs)
    except Exception as exc:  # noqa: BLE001 - hosted on anything unexpected
        err.write("routing failed (%s): every macOS job stays hosted\n" % type(exc).__name__)
        lines = [(key, False) for _g, key in OUTPUT_KEYS]
    for key, value in lines:
        out.write("%s=%s\n" % (key, "true" if value else "false"))
    return 0


if __name__ == "__main__":
    sys.exit(main())
