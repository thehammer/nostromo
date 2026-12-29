"""Which macOS runner pool one `CI` run uses: the decision table.

`scripts/selfhosted/trust.py` holds the rules and `scripts/ci_mac_runner.py decide` is what the
`changes` job of `ci.yml` runs. A repo variable `SELF_HOSTED_MACOS` (off|pilot|shards|all) chooses which
macOS job groups may go to the pool of self-hosted Tart VMs (label `nostromo-macos-vm`); everything else
stays on GitHub's `macos-26`. This repository is public, so the contract that matters most is the
negative one: an untrusted trigger (a fork, Dependabot, `pull_request_target`, ...) is NEVER routed to
the pool, and any doubt (no heartbeat, a saturated pool, an API error or a slow API) means hosted.

Tested from the outside, as a table:

* `trust.trusted_event`, `trust.tier_groups`, `trust.pool_capacity`, `trust.planned_jobs` and
  `trust.decide`, with plain values;
* `ci_mac_runner.count_busy` and `ci_mac_runner.main(["decide"], ...)` with a fake GitHub transport
  and a fake clock, so no network is touched and nothing sleeps;
* the real command line, as a subprocess, against nothing at all (tier off) and against a throwaway
  HTTP server on 127.0.0.1.

The suite never skips (`python-tooling-linux` fails on any reported skip).

    python3 -I -m unittest discover -s tests/ci_policy -p 'test_ci_mac_runner.py' -v
"""

import ast
import importlib.util
import io
import itertools
import json
import os
import re
import subprocess
import sys
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
TRUST_PATH = ROOT / "scripts" / "selfhosted" / "trust.py"
RUNNER_PATH = ROOT / "scripts" / "ci_mac_runner.py"
LABEL = "nostromo-macos-vm"
KEYS = ("sh_pymac", "sh_mac", "sh_rest")


def _load(name, path):
    spec = importlib.util.spec_from_file_location(name, str(path))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


trust = _load("redd_selfhosted_trust", TRUST_PATH)
cmr = _load("redd_ci_mac_runner", RUNNER_PATH)

NOW = 1_800_000_000
GATES_ALL = {"mac": True, "kit": True, "ios": True, "pymac": True, "rsmac": True, "bundle": True}
GATES_NONE = {k: False for k in GATES_ALL}
HB = "SELF_HOSTED_MACOS_HB_"


def ev(**over):
    """The keyword arguments of `trust.trusted_event`: a same-repo push to main by a person."""
    base = dict(event_name="push", ref="refs/heads/main", repo="o/r", head_repo="", actor="alice", pr_author="")
    base.update(over)
    return base


def pr(**over):
    """A pull request from a branch of this repository."""
    base = dict(event_name="pull_request", ref="refs/pull/7/merge", head_repo="o/r", pr_author="alice")
    base.update(over)
    return ev(**base)


def beat(host, slots=2, age=10, now=NOW):
    return {HB + host: "%d %d" % (now - age, slots)}


def pool(*hosts):
    """toJSON(vars) with a fresh 2-slot heartbeat for each host id."""
    out = {"SELF_HOSTED_MACOS": "all", "OTHER": "x"}
    for h in hosts:
        out.update(beat(h))
    return json.dumps(out)


BIG_POOL = pool("MACA", "MACB", "MACC", "MACD", "MACE")  # capacity 10: limit 20, room for any run


def decide(event=None, tier="all", vars_json=BIG_POOL, gates=GATES_ALL, busy=0, now=NOW):
    calls = []

    def count_busy():
        calls.append(1)
        if isinstance(busy, Exception):
            raise busy
        return busy

    result = trust.decide(event or ev(), tier, vars_json, gates, count_busy, now)
    return result, calls


def values(result):
    return tuple(result[g][0] for g in ("pymac", "mac", "rest"))


# ---------------------------------------------------------------------------
# Trigger: who may use the pool
# ---------------------------------------------------------------------------

class TrustedEventTests(unittest.TestCase):
    TABLE = [
        # (name, kwargs, trusted)
        ("push to main", ev(), True),
        ("manual dispatch on main", ev(event_name="workflow_dispatch"), True),
        ("manual dispatch on a feature branch", ev(event_name="workflow_dispatch", ref="refs/heads/feature/x"), True),
        ("pull request from a branch of this repository", pr(), True),
        ("pull request from a fork", pr(head_repo="evil/r"), False),
        ("pull request from a fork with the same repo name", pr(head_repo="evil/r", repo="o/r"), False),
        ("pull request with no head repository (a deleted fork)", pr(head_repo=""), False),
        ("pull request with an unknown head repository", pr(head_repo=None), False),
        ("pull request authored by Dependabot", pr(pr_author="dependabot[bot]"), False),
        ("pull request triggered by Dependabot", pr(actor="dependabot[bot]"), False),
        ("pull request with no author", pr(pr_author=""), False),
        ("push to main by Dependabot", ev(actor="dependabot[bot]"), False),
        ("dispatch by Dependabot", ev(event_name="workflow_dispatch", actor="dependabot[bot]"), False),
        ("push to a feature branch", ev(ref="refs/heads/feature/x"), False),
        ("push to a branch named like main", ev(ref="refs/heads/main-2"), False),
        ("push to a tag", ev(ref="refs/tags/v1"), False),
        ("push with no ref", ev(ref=""), False),
        ("pull_request_target", ev(event_name="pull_request_target", ref="refs/heads/main", head_repo="o/r"), False),
        ("pull_request_target from a fork", pr(event_name="pull_request_target", head_repo="evil/r"), False),
        ("merge_group", ev(event_name="merge_group", ref="refs/heads/gh-readonly-queue/main/pr-7-abc"), False),
        ("schedule", ev(event_name="schedule"), False),
        ("workflow_run", ev(event_name="workflow_run"), False),
        ("issue_comment", ev(event_name="issue_comment"), False),
        ("an unknown event", ev(event_name="repository_dispatch"), False),
        ("an empty event name", ev(event_name=""), False),
        ("a repository that is not OWNER/NAME", ev(repo=""), False),
    ]

    def test_decision_table(self):
        for name, kwargs, expected in self.TABLE:
            with self.subTest(name):
                trusted, reason = trust.trusted_event(**kwargs)
                self.assertIs(trusted, expected, reason)
                self.assertIsInstance(reason, str)
                self.assertTrue(reason)

    def test_the_table_has_both_outcomes(self):
        self.assertTrue(any(t for _n, _k, t in self.TABLE))
        self.assertTrue(any(not t for _n, _k, t in self.TABLE))

    def test_an_untrusted_trigger_is_hosted_for_every_group_even_with_a_healthy_idle_pool(self):
        for name, kwargs, trusted in self.TABLE:
            if trusted:
                continue
            with self.subTest(name):
                result, calls = decide(kwargs)
                self.assertEqual(values(result), (False, False, False), result)
                self.assertEqual(calls, [], "the pool must not even be counted for an untrusted trigger")

    def test_a_trusted_trigger_goes_to_the_pool_when_it_is_alive_and_not_saturated(self):
        for name, kwargs, trusted in self.TABLE:
            if not trusted:
                continue
            with self.subTest(name):
                result, _ = decide(kwargs)
                self.assertEqual(values(result), (True, True, True), result)


# ---------------------------------------------------------------------------
# Tier: which groups may use the pool
# ---------------------------------------------------------------------------

class TierTests(unittest.TestCase):
    def test_the_tiers_are_cumulative(self):
        self.assertEqual(trust.tier_groups("pilot"), {"pymac"})
        self.assertEqual(trust.tier_groups("shards"), {"pymac", "mac"})
        self.assertEqual(trust.tier_groups("all"), {"pymac", "mac", "rest"})
        self.assertEqual(trust.tier_groups("off"), set())

    def test_anything_but_the_four_exact_words_is_off(self):
        for tier in (None, "", " ", "TRUE", "true", "yes", "on", "Pilot", "PILOT", "ALL", "All", "pilot ", " all",
                     "shards,all", "1", "enabled", 1, True, ["all"]):
            with self.subTest(tier=tier):
                self.assertEqual(trust.tier_groups(tier), set())

    def test_off_means_all_three_hosted_and_the_pool_is_never_counted(self):
        for tier in (None, "", "off", "TRUE", "yes", "on", "Pilot"):
            with self.subTest(tier=tier):
                result, calls = decide(tier=tier)
                self.assertEqual(values(result), (False, False, False), result)
                self.assertEqual(calls, [])

    def test_each_tier_routes_exactly_its_groups_on_a_trusted_run_with_room(self):
        expected = {"pilot": (True, False, False), "shards": (True, True, False), "all": (True, True, True)}
        for tier, want in expected.items():
            with self.subTest(tier=tier):
                result, _ = decide(tier=tier)
                self.assertEqual(values(result), want, result)

    def test_every_group_carries_a_reason(self):
        for tier in ("off", "pilot", "shards", "all"):
            with self.subTest(tier=tier):
                result, _ = decide(tier=tier)
                self.assertEqual(set(result), {"pymac", "mac", "rest"})
                for group, (on, reason) in result.items():
                    self.assertIsInstance(on, bool)
                    self.assertTrue(isinstance(reason, str) and reason, (group, reason))


# ---------------------------------------------------------------------------
# Heartbeats: is a pool alive, and how big is it
# ---------------------------------------------------------------------------

class PoolCapacityTests(unittest.TestCase):
    def cap(self, variables):
        return trust.pool_capacity(json.dumps(variables), NOW)

    def test_no_heartbeat_is_no_capacity(self):
        self.assertEqual(self.cap({}), 0)
        self.assertEqual(self.cap({"SELF_HOSTED_MACOS": "all", "OTHER": "1"}), 0)

    def test_unusable_variables_json_is_no_capacity(self):
        for text in ("", "not json", "[]", "null", "42", '"x"'):
            with self.subTest(text=text):
                self.assertEqual(trust.pool_capacity(text, NOW), 0)

    def test_a_fresh_heartbeat_counts_its_slots(self):
        self.assertEqual(self.cap(beat("MACA", 1)), 1)
        self.assertEqual(self.cap(beat("MACA", 2)), 2)

    def test_two_fresh_hosts_add_up(self):
        both = dict(beat("MACA", 2), **beat("MACB", 2))
        self.assertEqual(self.cap(both), 4)
        self.assertEqual(self.cap(dict(beat("MACA", 1), **beat("MACB", 2))), 3)

    def test_a_stale_host_adds_nothing_beside_a_fresh_one(self):
        mixed = dict(beat("MACA", 2), **beat("MACB", 2, age=3600))
        self.assertEqual(self.cap(mixed), 2)

    def test_a_heartbeat_exactly_600_seconds_old_is_still_fresh_and_601_is_stale(self):
        self.assertEqual(self.cap(beat("MACA", 2, age=599)), 2)
        self.assertEqual(self.cap(beat("MACA", 2, age=600)), 2)
        self.assertEqual(self.cap(beat("MACA", 2, age=601)), 0)
        self.assertEqual(self.cap(beat("MACA", 2, age=86400)), 0)

    def test_a_heartbeat_from_the_far_future_is_not_a_fresh_host(self):
        self.assertEqual(self.cap(beat("MACA", 2, age=-3600)), 0)

    def test_malformed_heartbeats_add_nothing(self):
        stamp = NOW - 5
        values_ = [
            "abc",
            "123",
            "1 2 3",
            "",
            " ",
            "%d" % stamp,
            "%d  2" % stamp,
            "%d 2 3 4 5" % stamp,
            "%d two" % stamp,
            "-%d 2" % stamp,
            "%d -1" % stamp,
            "%d 1.5" % stamp,
            "0 0",
            "%d 0" % stamp,
            "%d 3" % stamp,
            "%d 9" % stamp,
            "%d 999" % stamp,
        ]
        for value in values_:
            with self.subTest(value=value):
                self.assertEqual(self.cap({HB + "MACA": value}), 0)

    def test_a_non_string_heartbeat_value_adds_nothing(self):
        for value in (None, 7, 1.5, True, ["%d 2" % (NOW - 1)], {"a": "b"}):
            with self.subTest(value=value):
                self.assertEqual(self.cap({HB + "MACA": value}), 0)

    def test_a_bad_host_id_adds_nothing(self):
        fresh = "%d 2" % (NOW - 5)
        for host in ("host1", "maca", "MacA", "MAC-A", "MAC A", "", "A" * 33):
            with self.subTest(host=host):
                self.assertEqual(self.cap({HB + host: fresh}), 0)

    def test_a_valid_host_id_is_letters_digits_and_underscore(self):
        fresh = "%d 2" % (NOW - 5)
        for host in ("MACA", "M1", "BUILD_HOST_01", "A" * 32):
            with self.subTest(host=host):
                self.assertEqual(self.cap({HB + host: fresh}), 2)

    def test_one_bad_heartbeat_does_not_spoil_a_good_one(self):
        both = {HB + "MACA": "garbage", HB + "MACB": "%d 2" % (NOW - 5)}
        self.assertEqual(self.cap(both), 2)

    def test_a_variable_that_is_not_a_heartbeat_name_never_counts(self):
        fresh = "%d 2" % (NOW - 5)
        for name in ("SELF_HOSTED_MACOS", "SELF_HOSTED_MACOS_HB", "SELF_HOSTED_MACOS_HEARTBEAT_MACA",
                     "XSELF_HOSTED_MACOS_HB_MACA", "self_hosted_macos_hb_MACA"):
            with self.subTest(name=name):
                self.assertEqual(self.cap({name: fresh}), 0)

    def test_no_capacity_means_hosted(self):
        stamp = NOW - 5
        cases = {
            "no heartbeat": "{}",
            "stale": json.dumps(beat("MACA", 2, age=601)),
            "zero slots": json.dumps({HB + "MACA": "%d 0" % stamp}),
            "0 0": json.dumps({HB + "MACA": "0 0"}),
            "malformed": json.dumps({HB + "MACA": "abc"}),
            "too many slots": json.dumps({HB + "MACA": "%d 3" % stamp}),
            "bad host id": json.dumps({HB + "maca": "%d 2" % stamp}),
            "unparseable variables": "oops",
        }
        for name, vars_json in cases.items():
            with self.subTest(name):
                result, _ = decide(vars_json=vars_json)
                self.assertEqual(values(result), (False, False, False), result)

    def test_a_heartbeat_exactly_600_seconds_old_still_routes_to_the_pool(self):
        result, _ = decide(vars_json=json.dumps(beat("MACA", 2, age=600)), tier="pilot", gates=GATES_ALL)
        self.assertEqual(values(result), (True, False, False))
        result, _ = decide(vars_json=json.dumps(beat("MACA", 2, age=601)), tier="pilot", gates=GATES_ALL)
        self.assertEqual(values(result), (False, False, False))


# ---------------------------------------------------------------------------
# Saturation: how many jobs the run would add to the pool
# ---------------------------------------------------------------------------

def gates(**on):
    return {k: bool(on.get(k)) for k in GATES_ALL}


class PlannedJobsTests(unittest.TestCase):
    def test_python_tooling_is_one_job(self):
        self.assertEqual(trust.planned_jobs({"pymac"}, gates(pymac=True)), 1)

    def test_the_mac_shards_are_three_jobs(self):
        self.assertEqual(trust.planned_jobs({"mac"}, gates(mac=True)), 3)

    def test_the_rest_group_is_bundle_check_kit_ios_tvos_and_rust_macos(self):
        # mac-bundle-check rides the `bundle` gate, ios and tvos both ride `ios`.
        self.assertEqual(trust.planned_jobs({"rest"}, gates(bundle=True)), 1)
        # A Mac shard change alone no longer plans the bundle job.
        self.assertEqual(trust.planned_jobs({"rest"}, gates(mac=True)), 0)
        self.assertEqual(trust.planned_jobs({"rest"}, gates(kit=True)), 1)
        self.assertEqual(trust.planned_jobs({"rest"}, gates(ios=True)), 2)
        self.assertEqual(trust.planned_jobs({"rest"}, gates(rsmac=True)), 1)
        self.assertEqual(trust.planned_jobs({"rest"}, GATES_ALL), 1 + 1 + 2 + 1)

    def test_a_false_gate_contributes_nothing(self):
        for group in ("pymac", "mac", "rest"):
            with self.subTest(group=group):
                self.assertEqual(trust.planned_jobs({group}, GATES_NONE), 0)
        self.assertEqual(trust.planned_jobs({"pymac", "mac", "rest"}, GATES_NONE), 0)
        # A gate of another group does not leak in.
        self.assertEqual(trust.planned_jobs({"pymac"}, gates(mac=True, kit=True, ios=True, rsmac=True, bundle=True)), 0)
        self.assertEqual(trust.planned_jobs({"mac"}, gates(pymac=True, kit=True, ios=True, rsmac=True, bundle=True)), 0)
        self.assertEqual(trust.planned_jobs({"rest"}, gates(pymac=True)), 0)

    def test_groups_add_up(self):
        self.assertEqual(trust.planned_jobs({"pymac", "mac"}, GATES_ALL), 4)
        self.assertEqual(trust.planned_jobs({"pymac", "mac", "rest"}, GATES_ALL), 9)

    def test_no_groups_plans_nothing(self):
        self.assertEqual(trust.planned_jobs(set(), GATES_ALL), 0)

    def test_a_missing_gate_counts_as_false(self):
        self.assertEqual(trust.planned_jobs({"pymac", "mac", "rest"}, {}), 0)
        self.assertEqual(trust.planned_jobs({"mac"}, {"mac": True}), 3)
        self.assertEqual(trust.planned_jobs({"rest"}, {"mac": True, "kit": True}), 1)  # no `bundle` key


class SaturationTests(unittest.TestCase):
    def test_the_limit_is_twice_the_capacity(self):
        # One host with 2 slots: limit 4. Tier shards with the mac and pymac gates plans 1 + 3 = 4.
        one_host = pool("MACA")
        g = gates(pymac=True, mac=True)
        result, _ = decide(tier="shards", vars_json=one_host, gates=g, busy=0)
        self.assertEqual(values(result), (True, True, False), "busy 0 + planned 4 == 2 x 2 is allowed")
        result, _ = decide(tier="shards", vars_json=one_host, gates=g, busy=1)
        self.assertEqual(values(result), (False, False, False), "busy 1 + planned 4 > 4 is hosted")

    def test_exactly_at_the_limit_is_self_hosted_and_one_over_is_hosted(self):
        two_hosts = pool("MACA", "MACB")  # capacity 4: limit 8
        g = gates(pymac=True)  # planned 1 for tier pilot
        for busy, on in ((0, True), (6, True), (7, True), (8, False), (9, False), (100, False)):
            with self.subTest(busy=busy):
                result, _ = decide(tier="pilot", vars_json=two_hosts, gates=g, busy=busy)
                self.assertEqual(values(result)[0], on, result)

    def test_the_limit_follows_the_capacity_of_every_fresh_host(self):
        g = gates(pymac=True)
        one_slot = json.dumps(beat("MACA", 1))  # limit 2
        for busy, on in ((1, True), (2, False)):
            with self.subTest(busy=busy):
                result, _ = decide(tier="pilot", vars_json=one_slot, gates=g, busy=busy)
                self.assertEqual(values(result)[0], on, result)

    def test_a_stale_host_does_not_raise_the_limit(self):
        stale_second = json.dumps(dict(beat("MACA", 2), **beat("MACB", 2, age=700)))  # capacity 2: limit 4
        g = gates(pymac=True)
        result, _ = decide(tier="pilot", vars_json=stale_second, gates=g, busy=3)
        self.assertEqual(values(result)[0], True)
        result, _ = decide(tier="pilot", vars_json=stale_second, gates=g, busy=4)
        self.assertEqual(values(result)[0], False)

    def test_a_saturated_pool_sends_every_group_of_the_tier_to_hosted_not_just_the_big_one(self):
        one_host = pool("MACA")
        result, _ = decide(tier="all", vars_json=one_host, gates=GATES_ALL, busy=0)  # planned 9 > 4
        self.assertEqual(values(result), (False, False, False), result)

    def test_a_run_with_no_job_for_the_tier_stays_hosted(self):
        result, calls = decide(tier="all", gates=GATES_NONE)
        self.assertEqual(values(result), (False, False, False), result)
        result, _ = decide(tier="pilot", gates=gates(mac=True, kit=True, ios=True, rsmac=True))
        self.assertEqual(values(result), (False, False, False), result)

    def test_the_busy_count_is_not_consulted_when_nothing_decided_before_it_needs_it(self):
        # Sanity for the table above: with room, the pool is counted exactly once.
        _, calls = decide(tier="pilot", gates=gates(pymac=True), busy=0)
        self.assertEqual(len(calls), 1)

    def test_a_failing_busy_count_means_hosted(self):
        for exc in (RuntimeError("boom"), OSError("down"), ValueError("bad"), TimeoutError("slow"), KeyError("k")):
            with self.subTest(exc=type(exc).__name__):
                result, calls = decide(busy=exc)
                self.assertEqual(values(result), (False, False, False), result)
                self.assertEqual(len(calls), 1)

    def test_a_failing_busy_count_reason_says_hosted_for_each_group_of_the_tier(self):
        result, _ = decide(tier="shards", busy=RuntimeError("boom"))
        self.assertEqual(values(result), (False, False, False))


class AllOrNothingTests(unittest.TestCase):
    def test_every_scenario_is_all_of_the_tier_or_none_of_it(self):
        events = [ev(), pr(), pr(head_repo="evil/r"), ev(ref="refs/heads/x"), ev(event_name="schedule"),
                  ev(event_name="workflow_dispatch")]
        pools = [BIG_POOL, pool("MACA"), "{}", json.dumps(beat("MACA", 2, age=700))]
        gate_sets = [GATES_ALL, GATES_NONE, gates(pymac=True), gates(mac=True, kit=True), gates(ios=True)]
        busies = [0, 3, 50, RuntimeError("x")]
        seen = set()
        for tier, event, vars_json, g, busy in itertools.product(
            ("off", "pilot", "shards", "all"), events, pools, gate_sets, busies
        ):
            result, _ = decide(event, tier, vars_json, g, busy)
            groups = trust.tier_groups(tier)
            on = {k for k, (flag, _r) in result.items() if flag}
            self.assertIn(on, (set(), groups), (tier, event, vars_json, g, busy, result))
            seen.add(bool(on))
        self.assertEqual(seen, {True, False}, "the scenarios must reach both outcomes")

    def test_in_tier_all_the_three_outputs_are_all_true_or_all_false(self):
        for event, busy in itertools.product([ev(), pr(head_repo="evil/r"), ev(ref="refs/heads/x")], [0, 40]):
            with self.subTest(event=event["event_name"], ref=event["ref"], busy=busy):
                result, _ = decide(event, "all", BIG_POOL, GATES_ALL, busy)
                self.assertEqual(len(set(values(result))), 1, result)


# ---------------------------------------------------------------------------
# The API client: counting busy jobs on the pool's label
# ---------------------------------------------------------------------------

class FakeClock:
    def __init__(self, t=1000.0):
        self.t = t

    def __call__(self):
        return self.t


class FakeGitHub:
    """A transport `(method, url, headers, timeout) -> (status, body)` that serves runs and jobs."""

    def __init__(self, runs=(), jobs=None, clock=None, tick=0.0):
        self.runs = list(runs)
        self.jobs = dict(jobs or {})
        self.calls = []
        self.clock = clock
        self.tick = tick
        self.exc = None
        self.override = None

    def __call__(self, method, url, headers, timeout):
        self.calls.append({"method": method, "url": url, "headers": dict(headers), "timeout": timeout})
        if self.clock is not None:
            self.clock.t += self.tick
        if self.exc is not None:
            raise self.exc
        if self.override is not None:
            return self.override
        path = url.split("?")[0]
        if re.search(r"/actions/workflows/[^/]+/runs$", path) or path.endswith("/actions/runs"):
            return 200, json.dumps({"workflow_runs": self.runs}).encode()
        m = re.search(r"/actions/runs/(\d+)/jobs$", path)
        if m:
            return 200, json.dumps({"jobs": self.jobs.get(int(m.group(1)), [])}).encode()
        return 404, b"{}"

    @property
    def urls(self):
        return [c["url"] for c in self.calls]


def run(run_id, status="in_progress"):
    return {"id": run_id, "status": status}


def job(status, labels=(LABEL,)):
    return {"status": status, "labels": list(labels)}


def api_for(fake, clock=None, token="tok"):
    return cmr.Api("https://api.example.test", token, transport=fake, clock=clock or FakeClock())


def busy_count(fake, own_run_id="100", clock=None):
    return cmr.count_busy(api_for(fake, clock), "o/r", LABEL, own_run_id)


class CountBusyTests(unittest.TestCase):
    def test_counts_queued_and_in_progress_jobs_on_the_pool_label(self):
        fake = FakeGitHub(
            runs=[run(1), run(2, "queued")],
            jobs={
                1: [job("in_progress"), job("queued"), job("completed")],
                2: [job("queued"), job("queued")],
            },
        )
        self.assertEqual(busy_count(fake), 4)

    def test_waiting_and_pending_pool_jobs_hold_a_slot_too(self):
        fake = FakeGitHub(runs=[run(1)], jobs={1: [job("waiting"), job("pending"), job("completed")]})
        self.assertEqual(busy_count(fake), 2)

    def test_a_job_with_another_label_is_not_the_pools(self):
        fake = FakeGitHub(
            runs=[run(1)],
            jobs={1: [job("in_progress", ["macos-26"]), job("queued", ["ubuntu-24.04"]), job("queued", []),
                      job("queued", ["nostromo-macos-vm2"]), job("queued", [LABEL])]},
        )
        self.assertEqual(busy_count(fake), 1)

    def test_a_job_whose_labels_include_the_pool_label_among_others_counts(self):
        fake = FakeGitHub(runs=[run(1)], jobs={1: [job("queued", ["self-hosted", "macOS", LABEL])]})
        self.assertEqual(busy_count(fake), 1)

    def test_a_job_without_labels_or_with_null_labels_is_not_the_pools(self):
        fake = FakeGitHub(runs=[run(1)], jobs={1: [{"status": "queued"}, {"status": "queued", "labels": None}]})
        self.assertEqual(busy_count(fake), 0)

    def test_the_run_being_decided_is_not_counted_against_itself(self):
        fake = FakeGitHub(runs=[run(100), run(101)], jobs={100: [job("queued")] * 3, 101: [job("queued")]})
        self.assertEqual(busy_count(fake, own_run_id="100"), 1)
        self.assertEqual(busy_count(fake, own_run_id=100), 1)

    def test_without_a_run_id_every_active_run_counts(self):
        fake = FakeGitHub(runs=[run(100), run(101)], jobs={100: [job("queued")] * 3, 101: [job("queued")]})
        self.assertEqual(busy_count(fake, own_run_id=None), 4)

    def test_completed_runs_hold_no_slot_and_are_not_even_asked_about(self):
        fake = FakeGitHub(
            runs=[run(1, "completed"), run(2, "in_progress")],
            jobs={1: [job("in_progress")], 2: [job("queued")]},
        )
        self.assertEqual(busy_count(fake), 1)
        self.assertFalse(any("/runs/1/" in u for u in fake.urls), fake.urls)

    def test_no_active_run_is_zero_busy(self):
        self.assertEqual(busy_count(FakeGitHub(runs=[])), 0)
        self.assertEqual(busy_count(FakeGitHub(runs=[run(1, "completed")])), 0)

    def test_every_call_is_a_get_to_the_given_api_with_the_token(self):
        fake = FakeGitHub(runs=[run(1)], jobs={1: [job("queued")]})
        busy_count(fake)
        self.assertGreaterEqual(len(fake.calls), 2)
        for call in fake.calls:
            self.assertEqual(call["method"], "GET")
            self.assertTrue(call["url"].startswith("https://api.example.test/repos/o/r/"), call["url"])
            self.assertEqual(call["headers"].get("Authorization"), "Bearer tok")

    def test_no_token_sends_no_authorization_header(self):
        fake = FakeGitHub(runs=[])
        cmr.count_busy(api_for(fake, token=""), "o/r", LABEL, "1")
        self.assertTrue(all("Authorization" not in c["headers"] for c in fake.calls))

    def test_fifteen_active_runs_take_sixteen_calls_and_are_counted(self):
        fake = FakeGitHub(runs=[run(i) for i in range(1, 16)], jobs={i: [job("queued")] for i in range(1, 16)})
        self.assertEqual(busy_count(fake, own_run_id="9999"), 15)
        self.assertEqual(len(fake.calls), 16)

    def test_more_than_fifteen_active_runs_is_an_error_never_an_undercount(self):
        fake = FakeGitHub(runs=[run(i) for i in range(1, 17)], jobs={i: [job("queued")] for i in range(1, 17)})
        with self.assertRaises(Exception):
            busy_count(fake, own_run_id="9999")
        self.assertLessEqual(len(fake.calls), 16)

    def test_the_own_run_does_not_use_up_the_call_budget(self):
        runs = [run(i) for i in range(1, 17)]  # 16 active runs, one of them this run
        fake = FakeGitHub(runs=runs, jobs={i: [job("queued")] for i in range(1, 17)})
        self.assertEqual(busy_count(fake, own_run_id="16"), 15)
        self.assertLessEqual(len(fake.calls), 16)

    def test_http_errors_are_errors(self):
        for status in (401, 403, 404, 429, 500, 502, 503):
            with self.subTest(status=status):
                fake = FakeGitHub()
                fake.override = (status, b'{"message": "no"}')
                with self.assertRaises(Exception):
                    busy_count(fake)

    def test_a_transport_exception_is_an_error(self):
        for exc in (TimeoutError("timed out"), OSError("reset"), ConnectionError("refused")):
            with self.subTest(exc=type(exc).__name__):
                fake = FakeGitHub()
                fake.exc = exc
                with self.assertRaises(Exception):
                    busy_count(fake)

    def test_a_body_that_is_not_json_or_not_the_expected_shape_is_an_error(self):
        for body in (b"<html>rate limited</html>", b"", b"[]", b"null", b'{"workflow_runs": "x"}', b'{"other": []}'):
            with self.subTest(body=body):
                fake = FakeGitHub()
                fake.override = (200, body)
                with self.assertRaises(Exception):
                    busy_count(fake)

    def test_a_jobs_response_in_the_wrong_shape_is_an_error(self):
        fake = FakeGitHub(runs=[run(1)])
        original = fake.__call__

        def transport(method, url, headers, timeout):
            if "/jobs" in url:
                return 200, b'{"jobs": "nope"}'
            return original(method, url, headers, timeout)

        with self.assertRaises(Exception):
            cmr.count_busy(api_for(transport), "o/r", LABEL, "9999")

    def test_a_deadline_that_passes_mid_count_is_an_error(self):
        clock = FakeClock()
        fake = FakeGitHub(
            runs=[run(i) for i in range(1, 6)], jobs={i: [job("queued")] for i in range(1, 6)}, clock=clock, tick=6.0
        )
        with self.assertRaises(Exception):
            busy_count(fake, clock=clock)
        self.assertLessEqual(len(fake.calls), 3, "the 15 s budget must stop the calls")

    def test_one_call_that_overruns_the_deadline_is_an_error_even_if_it_answered(self):
        clock = FakeClock()
        fake = FakeGitHub(runs=[], clock=clock, tick=20.0)
        with self.assertRaises(Exception):
            busy_count(fake, clock=clock)

    def test_each_call_is_given_the_time_that_is_left_as_its_timeout(self):
        clock = FakeClock()
        fake = FakeGitHub(runs=[run(1), run(2)], jobs={1: [], 2: []}, clock=clock, tick=4.0)
        busy_count(fake, clock=clock)
        timeouts = [c["timeout"] for c in fake.calls]
        self.assertTrue(all(0 < t <= 15 for t in timeouts), timeouts)
        self.assertEqual(timeouts, sorted(timeouts, reverse=True))


# ---------------------------------------------------------------------------
# main(["decide"]): the command the workflow runs
# ---------------------------------------------------------------------------

def env(tier="all", event=None, vars_json=BIG_POOL, **over):
    """The environment of the `Choose macOS runner pool` step."""
    e = event or ev()
    out = {
        "EVENT_NAME": e["event_name"],
        "REF": e["ref"],
        "REPO": e["repo"],
        "HEAD_REPO": e["head_repo"] or "",
        "ACTOR": e["actor"],
        "PR_AUTHOR": e["pr_author"] or "",
        "TIER": tier,
        "VARS_JSON": vars_json,
        "MAC": "true",
        "KIT": "true",
        "IOS": "true",
        "PYMAC": "true",
        "RSMAC": "true",
        "BUNDLE": "true",
        "GH_TOKEN": "ghs_SECRETSECRETSECRET",
        "GITHUB_RUN_ID": "100",
        "GITHUB_API_URL": "https://api.example.test",
    }
    out.update(over)
    return out


def call_main(environment, transport=None, clock=None, argv=("decide",)):
    out, err = io.StringIO(), io.StringIO()
    kwargs = {"now": NOW}
    if transport is not None:
        kwargs["transport"] = transport
    if clock is not None:
        kwargs["clock"] = clock
    code = cmr.main(list(argv), env=environment, out=out, err=err, **kwargs)
    return code, out.getvalue(), err.getvalue()


def outputs(stdout):
    return dict(line.split("=", 1) for line in stdout.splitlines())


ALL_HOSTED = "sh_pymac=false\nsh_mac=false\nsh_rest=false\n"
ALL_POOL = "sh_pymac=true\nsh_mac=true\nsh_rest=true\n"


class MainOutputContractTests(unittest.TestCase):
    def test_stdout_is_exactly_the_three_keys_in_order_with_true_or_false(self):
        for label, fake_busy, want in (("room", 0, ALL_POOL), ("saturated", 500, ALL_HOSTED)):
            with self.subTest(label):
                fake = FakeGitHub(runs=[run(7)], jobs={7: [job("queued")] * fake_busy})
                code, out, _ = call_main(env(), fake)
                self.assertEqual(code, 0)
                self.assertEqual(out, want)
                self.assertEqual([l.split("=")[0] for l in out.splitlines()], list(KEYS))
                self.assertTrue(all(l.split("=")[1] in ("true", "false") for l in out.splitlines()))

    def test_stderr_has_one_line_per_group_saying_where_it_goes_and_why(self):
        fake = FakeGitHub(runs=[])
        for tier, want in (("pilot", ("self-hosted", "hosted", "hosted")), ("shards", ("self-hosted", "self-hosted", "hosted")),
                           ("all", ("self-hosted",) * 3), ("off", ("hosted",) * 3)):
            with self.subTest(tier=tier):
                _, _, err = call_main(env(tier), fake)
                lines = [l for l in err.splitlines() if re.match(r"^[^:]+: (self-hosted|hosted) \(.+\)$", l)]
                self.assertEqual(len(lines), 3, err)
                for line, name, dest in zip(lines, (trust.GROUP_NAMES[g] for g in ("pymac", "mac", "rest")), want):
                    self.assertTrue(line.startswith("%s: %s (" % (name, dest)), line)

    def test_the_token_and_the_variables_are_never_printed(self):
        fake = FakeGitHub(runs=[])
        for tier in ("off", "all"):
            _, out, err = call_main(env(tier), fake)
            for secret in ("ghs_SECRETSECRETSECRET", "SELF_HOSTED_MACOS_HB_MACA"):
                self.assertNotIn(secret, out)
                self.assertNotIn(secret, err)

    def test_bad_arguments_exit_2_and_print_no_decision(self):
        for argv in ([], ["nope"], ["decide", "extra"], ["--help"], ["DECIDE"], [""]):
            with self.subTest(argv=argv):
                fake = FakeGitHub()
                code, out, err = call_main(env(), fake, argv=argv)
                self.assertEqual(code, 2)
                self.assertEqual(out, "")
                self.assertEqual(fake.calls, [])
                self.assertTrue(err)

    def test_an_empty_environment_is_hosted_and_still_exits_zero(self):
        fake = FakeGitHub()
        code, out, _ = call_main({}, fake)
        self.assertEqual((code, out), (0, ALL_HOSTED))
        self.assertEqual(fake.calls, [])

    def test_the_gates_arrive_through_the_environment(self):
        # Tier shards, one host with 2 slots (limit 4): the pymac and mac gates plan 1 + 3 = 4.
        fake = FakeGitHub(runs=[])
        base = env("shards", vars_json=pool("MACA"))
        code, out, _ = call_main(dict(base, KIT="false", IOS="false", RSMAC="false", BUNDLE="false"), fake)
        self.assertEqual(outputs(out), {"sh_pymac": "true", "sh_mac": "true", "sh_rest": "false"})
        code, out, _ = call_main(dict(base, MAC="false"), fake)  # plans 1 only
        self.assertEqual(outputs(out)["sh_pymac"], "true")
        code, out, _ = call_main(dict(base, MAC="false", PYMAC="false"), fake)  # nothing to run on the pool
        self.assertEqual(out, ALL_HOSTED)

    def test_a_gate_is_true_only_for_the_exact_word_true(self):
        fake = FakeGitHub(runs=[])
        for value in ("", "TRUE", "True", "1", "yes", "false"):
            with self.subTest(value=value):
                _, out, _ = call_main(
                    dict(env("pilot", vars_json=pool("MACA")), PYMAC=value, MAC="false", KIT="false", IOS="false",
                         RSMAC="false", BUNDLE="false"),
                    fake,
                )
                self.assertEqual(out, ALL_HOSTED)


class BundleGateRoutingTests(unittest.TestCase):
    """The bundle job is counted from `BUNDLE`, its own gate, not from `MAC`. The pool decision is
    all-or-nothing, so the count shows at the saturation limit: tier all, one 2-slot host (limit 4)."""

    def outputs_for(self, busy, **over):
        e = env("all", vars_json=pool("MACA"), MAC="false", KIT="false", IOS="false", PYMAC="false",
                RSMAC="false", BUNDLE="false")
        e.update(over)
        for key in [k for k, value in e.items() if value is None]:
            del e[key]
        fake = FakeGitHub(runs=[run(7)], jobs={7: [job("queued")] * busy})
        code, out, _ = call_main(e, fake)
        self.assertEqual(code, 0)
        return out

    def test_the_bundle_gate_alone_plans_exactly_one_job(self):
        self.assertEqual(self.outputs_for(3, BUNDLE="true"), ALL_POOL)
        self.assertEqual(self.outputs_for(4, BUNDLE="true"), ALL_HOSTED)

    def test_the_mac_gate_plans_the_three_shards_and_no_bundle_job(self):
        self.assertEqual(self.outputs_for(1, MAC="true"), ALL_POOL)
        self.assertEqual(self.outputs_for(1, MAC="true", BUNDLE="true"), ALL_HOSTED)

    def test_a_missing_bundle_input_counts_as_false_like_every_other_gate(self):
        self.assertEqual(self.outputs_for(0, BUNDLE=None), ALL_HOSTED)
        self.assertEqual(self.outputs_for(1, BUNDLE=None, MAC="true"), ALL_POOL)


class MainRoutingTableTests(unittest.TestCase):
    UNTRUSTED = [
        ("fork pull request", pr(head_repo="evil/r")),
        ("Dependabot as the actor", pr(actor="dependabot[bot]")),
        ("Dependabot as the pull request author", pr(pr_author="dependabot[bot]")),
        ("pull_request_target", pr(event_name="pull_request_target")),
        ("merge_group", ev(event_name="merge_group", ref="refs/heads/gh-readonly-queue/main/pr-1")),
        ("schedule", ev(event_name="schedule")),
        ("workflow_run", ev(event_name="workflow_run")),
        ("issue_comment", ev(event_name="issue_comment")),
        ("an unknown event", ev(event_name="release")),
        ("push to a branch other than main", ev(ref="refs/heads/feature/x")),
    ]
    TRUSTED = [
        ("push to main", ev()),
        ("workflow_dispatch", ev(event_name="workflow_dispatch", ref="refs/heads/feature/x")),
        ("pull request from a branch of the repository", pr()),
    ]

    def test_untrusted_triggers_are_hosted_in_every_tier_without_touching_the_api(self):
        for name, event in self.UNTRUSTED:
            for tier in ("pilot", "shards", "all"):
                with self.subTest(name, tier=tier):
                    fake = FakeGitHub(runs=[])
                    code, out, _ = call_main(env(tier, event), fake)
                    self.assertEqual((code, out), (0, ALL_HOSTED))
                    self.assertEqual(fake.calls, [])

    def test_trusted_triggers_go_to_the_pool_when_it_is_alive_and_idle(self):
        for name, event in self.TRUSTED:
            with self.subTest(name):
                code, out, _ = call_main(env("all", event), FakeGitHub(runs=[]))
                self.assertEqual((code, out), (0, ALL_POOL))

    def test_tier_off_never_touches_the_api_even_for_a_trusted_trigger(self):
        for tier in ("off", "", "TRUE", "yes", "on", "Pilot"):
            with self.subTest(tier=tier):
                fake = FakeGitHub(runs=[run(7)], jobs={7: [job("queued")]})
                code, out, _ = call_main(env(tier), fake)
                self.assertEqual((code, out), (0, ALL_HOSTED))
                self.assertEqual(fake.calls, [])

    def test_an_unset_tier_is_off(self):
        e = env()
        del e["TIER"]
        fake = FakeGitHub()
        self.assertEqual(call_main(e, fake)[:2], (0, ALL_HOSTED))
        self.assertEqual(fake.calls, [])

    def test_a_missing_dead_or_unparseable_pool_is_hosted(self):
        for label, vars_json in (("none", "{}"), ("stale", json.dumps(beat("MACA", 2, age=601))),
                                 ("malformed", json.dumps({HB + "MACA": "abc"})), ("garbage", "}{")):
            with self.subTest(label):
                code, out, _ = call_main(env(vars_json=vars_json), FakeGitHub(runs=[]))
                self.assertEqual((code, out), (0, ALL_HOSTED))

    def test_two_fresh_hosts_make_room_that_one_does_not(self):
        # Tier all with every gate plans 9 jobs: one host (limit 4) is saturated, five hosts are not.
        code, out, _ = call_main(env(vars_json=pool("MACA")), FakeGitHub(runs=[]))
        self.assertEqual(out, ALL_HOSTED)
        code, out, _ = call_main(env(vars_json=BIG_POOL), FakeGitHub(runs=[]))
        self.assertEqual(out, ALL_POOL)

    def test_the_boundary_through_the_api(self):
        # Tier pilot, one gate, one 2-slot host: limit 4. Other runs hold 3 or 4 pool jobs.
        e = dict(env("pilot", vars_json=pool("MACA")), MAC="false", KIT="false", IOS="false", RSMAC="false",
                 BUNDLE="false")
        for busy, want in ((3, ALL_HOSTED.replace("sh_pymac=false", "sh_pymac=true")), (4, ALL_HOSTED)):
            with self.subTest(busy=busy):
                fake = FakeGitHub(runs=[run(7), run(100)], jobs={7: [job("queued")] * busy, 100: [job("queued")] * 9})
                self.assertEqual(call_main(e, fake)[:2], (0, want))


class MainFailureModeTests(unittest.TestCase):
    """Any trouble counting the pool means hosted, and the step still succeeds."""

    def assert_hosted(self, fake, clock=None):
        code, out, err = call_main(env(), fake, clock)
        self.assertEqual(code, 0)
        self.assertEqual(out, ALL_HOSTED)
        self.assertEqual(len([l for l in err.splitlines() if re.search(r": hosted \(", l)]), 3, err)
        self.assertNotIn("Traceback", err)
        return err

    def test_the_fake_server_would_otherwise_say_self_hosted(self):
        self.assertEqual(call_main(env(), FakeGitHub(runs=[run(7)], jobs={7: [job("queued")]}))[:2], (0, ALL_POOL))

    def test_an_http_500_is_hosted(self):
        fake = FakeGitHub()
        fake.override = (500, b"")
        self.assert_hosted(fake)

    def test_other_http_errors_are_hosted(self):
        for status in (401, 403, 404, 429, 502, 503):
            with self.subTest(status=status):
                fake = FakeGitHub()
                fake.override = (status, b'{"message": "x"}')
                self.assert_hosted(fake)

    def test_a_transport_exception_such_as_a_timeout_is_hosted(self):
        for exc in (TimeoutError("timed out"), OSError("reset"), ConnectionRefusedError(), RuntimeError("boom")):
            with self.subTest(exc=type(exc).__name__):
                fake = FakeGitHub()
                fake.exc = exc
                self.assert_hosted(fake)

    def test_a_body_that_is_not_json_is_hosted(self):
        for body in (b"<html>", b"", b"{", b"null"):
            with self.subTest(body=body):
                fake = FakeGitHub()
                fake.override = (200, body)
                self.assert_hosted(fake)

    def test_the_fifteen_second_deadline_passing_is_hosted(self):
        clock = FakeClock()
        fake = FakeGitHub(
            runs=[run(i) for i in range(1, 8)], jobs={i: [job("queued")] for i in range(1, 8)}, clock=clock, tick=6.0
        )
        self.assert_hosted(fake, clock)
        self.assertLessEqual(len(fake.calls), 3)

    def test_a_single_slow_answer_is_hosted(self):
        clock = FakeClock()
        self.assert_hosted(FakeGitHub(runs=[], clock=clock, tick=30.0), clock)

    def test_more_than_fifteen_active_runs_is_hosted_and_stays_within_sixteen_calls(self):
        fake = FakeGitHub(runs=[run(i) for i in range(1, 17)], jobs={i: [job("queued")] for i in range(1, 17)})
        self.assert_hosted(fake)
        self.assertLessEqual(len(fake.calls), 16)

    def test_fifteen_active_runs_is_within_the_cap_and_decided_normally(self):
        fake = FakeGitHub(runs=[run(i) for i in range(1, 16)], jobs={i: [] for i in range(1, 16)})
        self.assertEqual(call_main(env(), fake)[:2], (0, ALL_POOL))
        self.assertEqual(len(fake.calls), 16)

    def test_a_busy_pool_full_of_other_runs_is_hosted_not_an_error(self):
        # Limit 20; the other runs hold 12 pool jobs and this run plans 9.
        fake = FakeGitHub(runs=[run(1), run(2)], jobs={1: [job("in_progress")] * 6, 2: [job("queued")] * 6})
        self.assertEqual(call_main(env(), fake)[:2], (0, ALL_HOSTED))

    def test_the_run_being_decided_does_not_make_itself_saturated(self):
        fake = FakeGitHub(runs=[run(100)], jobs={100: [job("queued")] * 99})
        self.assertEqual(call_main(env(), fake)[:2], (0, ALL_POOL))

    def test_a_pool_job_of_another_label_in_another_run_is_not_busy(self):
        fake = FakeGitHub(runs=[run(7)], jobs={7: [job("queued", ["macos-26"])] * 99})
        self.assertEqual(call_main(env(), fake)[:2], (0, ALL_POOL))


# ---------------------------------------------------------------------------
# The real command line
# ---------------------------------------------------------------------------

def run_cli(extra_env, argv=("decide",), timeout=60):
    environment = {"PATH": os.environ.get("PATH", "/usr/bin:/bin")}
    environment.update(extra_env)
    return subprocess.run(
        [sys.executable, "-I", str(RUNNER_PATH)] + list(argv),
        cwd=str(ROOT),
        env=environment,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        universal_newlines=True,
        timeout=timeout,
    )


def live_pool_vars(*hosts, slots=2):
    stamp = int(time.time()) - 5
    return json.dumps({HB + h: "%d %d" % (stamp, slots) for h in hosts})


class CommandLineTests(unittest.TestCase):
    def test_tier_off_prints_three_false_lines_and_exits_zero_without_any_network(self):
        done = run_cli({
            "TIER": "off", "EVENT_NAME": "push", "REF": "refs/heads/main", "REPO": "o/r", "ACTOR": "alice",
            "VARS_JSON": live_pool_vars("MACA"), "MAC": "true", "PYMAC": "true",
            # Nothing listens here: any call would be an error, and none is made.
            "GITHUB_API_URL": "http://127.0.0.1:1",
        })
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(done.stdout, ALL_HOSTED)

    def test_a_bare_environment_is_hosted_and_exits_zero(self):
        done = run_cli({})
        self.assertEqual((done.returncode, done.stdout), (0, ALL_HOSTED))

    def test_bad_arguments_exit_2(self):
        done = run_cli({"TIER": "off"}, argv=("nope",))
        self.assertEqual(done.returncode, 2)
        self.assertEqual(done.stdout, "")

    def test_an_unreachable_api_is_hosted_and_exits_zero(self):
        done = run_cli({
            "TIER": "pilot", "EVENT_NAME": "push", "REF": "refs/heads/main", "REPO": "o/r", "ACTOR": "alice",
            "VARS_JSON": live_pool_vars("MACA"), "PYMAC": "true", "GH_TOKEN": "t", "GITHUB_RUN_ID": "1",
            "GITHUB_API_URL": "http://127.0.0.1:1",
        })
        self.assertEqual((done.returncode, done.stdout), (0, ALL_HOSTED), done.stderr)

    def test_the_script_runs_under_isolated_mode_from_another_directory(self):
        done = subprocess.run(
            [sys.executable, "-I", str(RUNNER_PATH), "decide"],
            cwd=str(TRUST_PATH.parent),
            env={"PATH": os.environ.get("PATH", ""), "TIER": "off"},
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, universal_newlines=True, timeout=60,
        )
        self.assertEqual((done.returncode, done.stdout), (0, ALL_HOSTED), done.stderr)


class _Handler(BaseHTTPRequestHandler):
    def do_GET(self):  # noqa: N802
        self.server.paths.append(self.path)
        status, body = self.server.respond(self.path.split("?")[0])
        payload = body if isinstance(body, bytes) else json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def log_message(self, *args):  # silence
        pass


class LocalApiTests(unittest.TestCase):
    """The real HTTP client against a throwaway server on 127.0.0.1."""

    def serve(self, respond):
        server = HTTPServer(("127.0.0.1", 0), _Handler)
        server.paths = []
        server.respond = respond
        thread = threading.Thread(target=server.serve_forever)
        thread.daemon = True
        thread.start()

        def stop():
            server.shutdown()
            server.server_close()
            thread.join(10)

        self.addCleanup(stop)
        return server

    @staticmethod
    def respond_with(other_jobs, active=2):
        def respond(path):
            if re.search(r"/actions/workflows/[^/]+/runs$", path) or path.endswith("/actions/runs"):
                runs = [{"id": 100, "status": "in_progress"}]
                runs += [{"id": 200 + i, "status": "in_progress"} for i in range(active)]
                runs += [{"id": 9, "status": "completed"}]
                return 200, {"workflow_runs": runs}
            m = re.search(r"/actions/runs/(\d+)/jobs$", path)
            if m:
                rid = int(m.group(1))
                if rid == 100:
                    return 200, {"jobs": [{"status": "queued", "labels": [LABEL]}] * 50}
                if rid == 200:
                    return 200, {"jobs": [{"status": "queued", "labels": [LABEL]}] * other_jobs}
                return 200, {"jobs": [{"status": "queued", "labels": ["macos-26"]}] * 9}
            return 404, {}
        return respond

    def cli(self, server, **over):
        e = {
            "TIER": "pilot", "EVENT_NAME": "push", "REF": "refs/heads/main", "REPO": "o/r", "ACTOR": "alice",
            "VARS_JSON": live_pool_vars("MACA"), "PYMAC": "true", "GH_TOKEN": "t", "GITHUB_RUN_ID": "100",
            "GITHUB_API_URL": "http://127.0.0.1:%d" % server.server_address[1],
        }
        e.update(over)
        return run_cli(e)

    def test_one_free_slot_of_room_is_self_hosted_and_none_is_hosted(self):
        # One 2-slot host: limit 4; this run plans 1 (pymac). Other runs hold 3 -> 4 <= 4, or 4 -> 5 > 4.
        for held, want in ((3, "sh_pymac=true\nsh_mac=false\nsh_rest=false\n"), (4, ALL_HOSTED)):
            with self.subTest(held=held):
                server = self.serve(self.respond_with(held))
                done = self.cli(server)
                self.assertEqual((done.returncode, done.stdout), (0, want), done.stderr)
                self.assertTrue(server.paths)

    def test_an_http_500_from_the_api_is_hosted(self):
        server = self.serve(lambda path: (500, {"message": "boom"}))
        done = self.cli(server)
        self.assertEqual((done.returncode, done.stdout), (0, ALL_HOSTED), done.stderr)

    def test_a_non_json_answer_is_hosted(self):
        server = self.serve(lambda path: (200, b"<html>not json</html>"))
        done = self.cli(server)
        self.assertEqual((done.returncode, done.stdout), (0, ALL_HOSTED), done.stderr)

    def test_an_untrusted_trigger_never_reaches_the_api(self):
        server = self.serve(self.respond_with(0))
        done = self.cli(server, EVENT_NAME="pull_request", REF="refs/pull/1/merge", HEAD_REPO="evil/r",
                        PR_AUTHOR="mallory")
        self.assertEqual((done.returncode, done.stdout), (0, ALL_HOSTED), done.stderr)
        self.assertEqual(server.paths, [])


# ---------------------------------------------------------------------------
# Four-field heartbeats: `"<epoch> <slots> <running> <queued>"`
#
# A host that reports its own pool jobs lets the router skip the API. `running` is that host's own
# count (summed over hosts); `queued` is what the host sees waiting on the label, the same queue for
# every host (so the largest one, never the sum).
# ---------------------------------------------------------------------------

def beat4(host, running=0, queued=0, slots=2, age=10, now=NOW):
    return {HB + host: "%d %d %d %d" % (now - age, slots, running, queued)}


def merged(*parts):
    out = {"SELF_HOSTED_MACOS": "all"}
    for part in parts:
        out.update(part)
    return out


def variables(*parts):
    """toJSON(vars) holding the given heartbeats."""
    return json.dumps(merged(*parts))


# Capacity 10 (limit 20), every host four-field and idle.
BIG_POOL4 = variables(*[beat4(h) for h in ("MACA", "MACB", "MACC", "MACD", "MACE")])


def busy_of(*parts):
    return trust.heartbeat_busy(variables(*parts), NOW)


class FourFieldCapacityTests(unittest.TestCase):
    def cap(self, *parts):
        return trust.pool_capacity(variables(*parts), NOW)

    def test_a_fresh_four_field_heartbeat_counts_its_slots(self):
        self.assertEqual(self.cap(beat4("MACA", slots=1)), 1)
        self.assertEqual(self.cap(beat4("MACA", running=2, queued=7, slots=2)), 2)

    def test_the_counts_do_not_change_the_capacity_even_at_their_widest(self):
        self.assertEqual(self.cap(beat4("MACA", running=999, queued=99999)), 2)

    def test_two_field_and_four_field_hosts_add_up(self):
        self.assertEqual(self.cap(beat4("MACA"), beat4("MACB", slots=1)), 3)
        self.assertEqual(self.cap(beat4("MACA"), beat("MACB", 1)), 3)

    def test_the_same_freshness_rule_applies(self):
        for age, want in ((600, 2), (601, 0), (86400, 0), (-3600, 0)):
            with self.subTest(age=age):
                self.assertEqual(self.cap(beat4("MACA", age=age)), want)

    def test_the_same_slot_rule_applies(self):
        for slots in (0, 3, 999):
            with self.subTest(slots=slots):
                self.assertEqual(self.cap(beat4("MACA", slots=slots)), 0)

    def test_a_stopped_host_still_says_0_0(self):
        self.assertEqual(self.cap({HB + "MACA": "0 0"}), 0)
        self.assertEqual(self.cap({HB + "MACA": "0 0"}, beat4("MACB")), 2)

    def test_malformed_heartbeats_add_nothing(self):
        stamp = NOW - 5
        malformed = [
            "%d 2 1 0 9" % stamp,  # five fields, a trailing count
            "%d 2 1 0 0" % stamp,  # five fields
            "%d 2 one 0" % stamp,  # a non-number
            "%d 2 1 none" % stamp,
            "%d 2 -1 0" % stamp,
            "%d 2 1 1.5" % stamp,
            "%d 2 1 100000" % stamp,  # 6-digit queued
            "%d 2 1000 0" % stamp,  # 4-digit running
            "%d 2 1 0 " % stamp,  # trailing space
            "%d 2 " % stamp,
            "%d 2  1 0" % stamp,  # double space
            "%d 2 1  0" % stamp,
            " %d 2 1 0" % stamp,
            "%d\t2\t1\t0" % stamp,
        ]
        for value in malformed:
            with self.subTest(value=value):
                self.assertEqual(self.cap({HB + "MACA": value}), 0)
                self.assertEqual(self.cap({HB + "MACA": value}, beat4("MACB")), 2)

    def test_heartbeats_keeps_its_four_part_shape(self):
        parts = merged(beat4("MACA", running=1, queued=3, slots=1), beat4("MACB", age=700), {HB + "MACC": "junk"})
        self.assertEqual(
            trust.heartbeats(json.dumps(parts), NOW),
            [("MACA", 1, 10, True), ("MACB", 0, 700, False), ("MACC", 0, None, False)],
        )


class HeartbeatBusyTests(unittest.TestCase):
    def test_one_host_is_its_running_plus_its_queued(self):
        self.assertEqual(busy_of(beat4("MACA", running=1, queued=3)), 4)

    def test_running_is_summed_and_queued_is_the_largest_seen(self):
        self.assertEqual(busy_of(beat4("MACA", running=2, queued=5), beat4("MACB", running=1, queued=3)), 8)
        self.assertEqual(busy_of(beat4("MACA", running=1, queued=3), beat4("MACB", running=2, queued=5)), 8)

    def test_an_idle_pool_is_zero_busy_not_unknown(self):
        got = busy_of(beat4("MACA"), beat4("MACB"))
        self.assertIsNotNone(got)
        self.assertEqual(got, 0)

    def test_no_fresh_host_is_unknown(self):
        for label, vars_json in (
            ("no heartbeat", "{}"),
            ("garbage", "not json"),
            ("stale", variables(beat4("MACA", age=601))),
            ("zero slots", variables(beat4("MACA", slots=0))),
            ("too many slots", variables(beat4("MACA", slots=3))),
            ("stopped", variables({HB + "MACA": "0 0"})),
            ("malformed", variables({HB + "MACA": "%d 2 1 0 0" % (NOW - 5)})),
        ):
            with self.subTest(label):
                self.assertIsNone(trust.heartbeat_busy(vars_json, NOW))

    def test_any_fresh_two_field_host_makes_it_unknown(self):
        self.assertIsNone(busy_of(beat("MACA", 2)))
        self.assertIsNone(busy_of(beat4("MACA", running=1), beat("MACB", 2)))
        self.assertIsNone(busy_of(beat("MACA", 1), beat4("MACB", running=1)))

    def test_counts_older_than_180_seconds_are_unknown(self):
        """A host that died just after saying "idle" must not switch the saturation limit off."""
        self.assertEqual(busy_of(beat4("MACA", running=1, queued=2, age=180)), 3)
        self.assertIsNone(busy_of(beat4("MACA", running=1, queued=2, age=181)))
        self.assertIsNone(busy_of(beat4("MACA"), beat4("MACB", age=600)))

    def test_hosts_that_give_no_capacity_are_ignored(self):
        live = beat4("MACA", running=1, queued=2)
        ignored = {
            "stale two-field": beat("MACB", 2, age=700),
            "stale four-field": beat4("MACB", running=50, queued=50, age=700),
            "zero-slot two-field": beat("MACB", 0),
            "zero-slot four-field": beat4("MACB", running=50, queued=50, slots=0),
            "stopped": {HB + "MACB": "0 0"},
            "too many slots": beat4("MACB", running=50, queued=50, slots=3),
            "malformed": {HB + "MACB": "%d 2 50 0 0" % (NOW - 5)},
            "bad host id": beat4("macb", running=50, queued=50),
        }
        for label, other in ignored.items():
            with self.subTest(label):
                self.assertEqual(busy_of(live, other), 3)


class PoolWorkingTests(unittest.TestCase):
    """Is some host running a job right now, free slots or not? (Read by the watchdog.)"""

    def working(self, *parts):
        return trust.pool_working(variables(*parts), NOW)

    def test_a_recent_host_with_a_running_job_is_working_even_with_no_slots(self):
        self.assertIs(self.working(beat4("MACA", running=1, slots=0)), True)
        self.assertIs(self.working(beat4("MACA", slots=0), beat4("MACB", running=2, slots=0, age=600)), True)

    def test_everything_else_is_not_working(self):
        rows = {
            "nothing": {},
            "no running job": beat4("MACA", running=0, queued=9, slots=0),
            "stale": beat4("MACA", running=2, slots=0, age=601),
            "from the future": beat4("MACA", running=2, slots=0, age=-3600),
            "no counts": beat("MACA", 0),
            "stopped": {HB + "MACA": "0 0"},
            "too many slots": beat4("MACA", running=2, slots=3),
            "bad host id": beat4("maca", running=2),
            "malformed": {HB + "MACA": "%d 0 1 0 0" % (NOW - 5)},
        }
        for name, part in rows.items():
            with self.subTest(name):
                self.assertIs(self.working(part), False)


# ---------------------------------------------------------------------------
# Three-field heartbeats: `"<epoch> <slots> <running>"`, the queue is unknown
# ---------------------------------------------------------------------------

def beat3(host, running=0, slots=2, age=10, now=NOW):
    return {HB + host: "%d %d %d" % (now - age, slots, running)}


class ThreeFieldHeartbeatTests(unittest.TestCase):
    def test_a_fresh_three_field_heartbeat_counts_its_slots(self):
        self.assertEqual(trust.pool_capacity(variables(beat3("MACA", slots=1)), NOW), 1)
        self.assertEqual(trust.pool_capacity(variables(beat3("MACA", running=2), beat4("MACB", slots=1)), NOW), 3)

    def test_an_unknown_queue_is_never_counted_as_empty(self):
        self.assertEqual(trust.pool_capacity(variables(beat3("MACA")), NOW), 2, "the host is fresh")
        self.assertIsNone(busy_of(beat3("MACA")))
        self.assertIsNone(busy_of(beat3("MACA", running=1)))
        self.assertIsNone(busy_of(beat3("MACA", running=1), beat4("MACB", running=1, queued=3)))
        self.assertIsNone(busy_of(beat4("MACA", queued=3), beat3("MACB")))

    def test_a_recent_three_field_host_with_a_running_job_is_working(self):
        for slots in (0, 2):
            with self.subTest(slots=slots):
                self.assertIs(trust.pool_working(variables(beat3("MACA", running=1, slots=slots)), NOW), True)

    def test_a_three_field_host_that_is_idle_or_stale_is_not_working(self):
        self.assertIs(trust.pool_working(variables(beat3("MACA", running=0, slots=0)), NOW), False)
        self.assertIs(trust.pool_working(variables(beat3("MACA", running=1, slots=0, age=601)), NOW), False)

    def test_routing_with_a_three_field_host_asks_the_api(self):
        fake = FakeGitHub(runs=[run(7)], jobs={7: [job("queued")]})
        code, out, err = call_main(only_pymac(vars_json=variables(beat3("MACA", running=1))), fake)
        self.assertEqual((code, out), (0, PYMAC_POOL), err)
        self.assertEqual(len(fake.calls), 2)
        self.assertEqual(busy_lines(err), [FROM_API], err)


class NoCalls:
    """A transport that records (and refuses) every call. `decide` turns a transport error into
    "hosted", so the tests assert on `calls` as well as on the outputs."""

    def __init__(self):
        self.calls = []

    def __call__(self, method, url, headers, timeout):
        self.calls.append((method, url))
        raise AssertionError("the API must not be called: %s %s" % (method, url))


def busy_lines(err):
    return [line for line in err.splitlines() if line.startswith("busy pool jobs:")]


FROM_API = "busy pool jobs: from the API (a heartbeat has no recent counts)"


def only_pymac(tier="pilot", **over):
    """The step's environment for a run that plans exactly one job (python-tooling-macos)."""
    return env(tier, MAC="false", KIT="false", IOS="false", RSMAC="false", BUNDLE="false", **over)


PYMAC_POOL = "sh_pymac=true\nsh_mac=false\nsh_rest=false\n"


class MainHeartbeatBusyTests(unittest.TestCase):
    def test_four_field_heartbeats_decide_without_any_api_call(self):
        transport = NoCalls()
        code, out, err = call_main(env(vars_json=BIG_POOL4), transport)
        self.assertEqual(transport.calls, [])
        self.assertEqual((code, out), (0, ALL_POOL), err)

    def test_the_log_says_the_count_came_from_the_heartbeats(self):
        vars_json = variables(
            beat4("MACA", running=1, queued=1), beat4("MACB", running=1, queued=0), beat4("MACC", running=9, age=700)
        )
        _, _, err = call_main(only_pymac(vars_json=vars_json), NoCalls())
        self.assertEqual(busy_lines(err), ["busy pool jobs: 3 (from 2 heartbeats)"], err)

    def test_one_heartbeat_is_singular(self):
        _, _, err = call_main(only_pymac(vars_json=variables(beat4("MACA", queued=3))), NoCalls())
        self.assertEqual(busy_lines(err), ["busy pool jobs: 3 (from 1 heartbeat)"], err)

    def test_exactly_twice_the_capacity_is_self_hosted_and_one_over_is_hosted(self):
        # Two 2-slot hosts: limit 8. This run plans 1. Queued is the same queue seen twice.
        for running_b, want in ((0, PYMAC_POOL), (1, ALL_HOSTED)):
            with self.subTest(busy=7 + running_b):
                vars_json = variables(
                    beat4("MACA", running=2, queued=5), beat4("MACB", running=running_b, queued=5)
                )
                transport = NoCalls()
                code, out, err = call_main(only_pymac(vars_json=vars_json), transport)
                self.assertEqual(transport.calls, [])
                self.assertEqual((code, out), (0, want), err)
                self.assertEqual(busy_lines(err), ["busy pool jobs: %d (from 2 heartbeats)" % (7 + running_b)])

    def test_one_two_field_host_means_the_api_is_asked_as_before(self):
        # The four-field host's own numbers would say "saturated"; the API says idle, and the API wins.
        vars_json = variables(beat4("MACA", running=50, queued=50), beat("MACB", 2))
        fake = FakeGitHub(runs=[run(7)], jobs={7: [job("queued")]})
        code, out, err = call_main(only_pymac(vars_json=vars_json), fake)
        self.assertEqual((code, out), (0, PYMAC_POOL), err)
        self.assertEqual(len(fake.calls), 2)
        self.assertEqual(busy_lines(err), [FROM_API], err)

    def test_one_two_field_host_means_a_saturated_api_answer_is_hosted(self):
        vars_json = variables(beat4("MACA"), beat("MACB", 2))  # limit 8, heartbeats alone say idle
        fake = FakeGitHub(runs=[run(7)], jobs={7: [job("queued")] * 8})
        code, out, err = call_main(only_pymac(vars_json=vars_json), fake)
        self.assertEqual((code, out), (0, ALL_HOSTED), err)
        self.assertTrue(fake.calls)

    def test_a_stale_two_field_host_does_not_bring_the_api_back(self):
        vars_json = variables(beat4("MACA"), beat("MACB", 2, age=700))
        transport = NoCalls()
        code, out, err = call_main(only_pymac(vars_json=vars_json), transport)
        self.assertEqual(transport.calls, [])
        self.assertEqual((code, out), (0, PYMAC_POOL), err)

    def test_old_counts_bring_the_api_back(self):
        fake = FakeGitHub(runs=[run(7)], jobs={7: [job("queued")] * 4})
        code, out, err = call_main(only_pymac(vars_json=variables(beat4("MACA", age=570))), fake)
        self.assertEqual((code, out), (0, ALL_HOSTED), err)
        self.assertEqual(busy_lines(err), [FROM_API], err)

    def test_many_active_runs_do_not_matter_when_the_heartbeats_answer(self):
        four = [beat4(h) for h in ("MACA", "MACB", "MACC", "MACD", "MACE")]
        two = [beat(h) for h in ("MACA", "MACB", "MACC", "MACD", "MACE")]
        for label, parts, want in (("four-field", four, ALL_POOL), ("two-field", two, ALL_HOSTED)):
            with self.subTest(label):
                fake = FakeGitHub(runs=[run(i) for i in range(1, 21)], jobs={})
                code, out, err = call_main(env(vars_json=variables(*parts)), fake)
                self.assertEqual((code, out), (0, want), err)
                if label == "four-field":
                    self.assertEqual(fake.calls, [])
                else:
                    self.assertTrue(fake.calls)
                    self.assertEqual(busy_lines(err), [FROM_API], err)

    def test_an_untrusted_trigger_is_still_hosted(self):
        for name, event in MainRoutingTableTests.UNTRUSTED:
            with self.subTest(name):
                transport = NoCalls()
                code, out, _ = call_main(env("all", event, vars_json=BIG_POOL4), transport)
                self.assertEqual((code, out), (0, ALL_HOSTED))
                self.assertEqual(transport.calls, [])

    def test_tier_off_is_still_hosted(self):
        transport = NoCalls()
        code, out, _ = call_main(env("off", vars_json=BIG_POOL4), transport)
        self.assertEqual((code, out), (0, ALL_HOSTED))
        self.assertEqual(transport.calls, [])

    def test_the_real_command_line_routes_to_an_idle_four_field_pool_without_a_reachable_api(self):
        stamp = int(time.time()) - 5
        done = run_cli({
            "TIER": "pilot", "EVENT_NAME": "push", "REF": "refs/heads/main", "REPO": "o/r", "ACTOR": "alice",
            "VARS_JSON": json.dumps({HB + "MACA": "%d 2 0 0" % stamp}), "PYMAC": "true", "GH_TOKEN": "t",
            "GITHUB_RUN_ID": "1", "GITHUB_API_URL": "http://127.0.0.1:1",  # nothing listens here
        })
        self.assertEqual((done.returncode, done.stdout), (0, PYMAC_POOL), done.stderr)


# ---------------------------------------------------------------------------
# Never skips
# ---------------------------------------------------------------------------

class SuiteNeverSkipsTests(unittest.TestCase):
    """The CI job greps this suite's output for the skip report and fails on it; this is a
    source-level second guard, parsed with `ast` so it can describe what it forbids."""

    def test_this_module_defines_no_skip_decorator_or_skipTest_call(self):
        with open(__file__, "r", encoding="utf-8") as f:
            tree = ast.parse(f.read())
        for node in ast.walk(tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                for dec in node.decorator_list:
                    self.assertNotIn("skip", ast.dump(dec).lower(), "%s carries a skip-shaped decorator" % node.name)
            if isinstance(node, ast.Call):
                target = node.func
                name = getattr(target, "attr", None) or getattr(target, "id", None)
                self.assertNotEqual(name, "skipTest", "a skipTest(...) call was found in this module")


if __name__ == "__main__":
    unittest.main()
