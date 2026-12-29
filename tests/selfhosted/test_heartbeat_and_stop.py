"""Heartbeat variable, pause/stop and capacity of the self-hosted macOS pool.

The `changes` job of ci.yml routes work to the pool only while `SELF_HOSTED_MACOS_HB_<HOST_ID>` is
fresh and non-zero, so the heartbeat format and its zeroing on pause/stop are the contract.

Run with:
    python3 -I -m unittest discover -s tests/selfhosted -v
"""

import os
import re
import unittest

import selfhosted_fakes as fk
from selfhosted_fakes import sv
from test_slots_and_guards import GUARDS

VAR = "SELF_HOSTED_MACOS_HB_MINI1"


class HeartbeatTests(fk.HarnessCase):
    def test_the_heartbeat_is_the_epoch_the_slots_the_running_jobs_and_the_queued_jobs(self):
        self.make_supervisor(SLOTS=2)
        self.sup.tick()
        self.assertEqual(self.fg.variables[VAR], "%d 2 0 0" % int(self.clock()))
        self.assertRegex(self.fg.variables[VAR], r"^[0-9]+ [0-9]+ [0-9]+ [0-9]+$")

    def test_a_single_slot_host_reports_one_slot(self):
        self.make_supervisor(SLOTS=1)
        self.sup.tick()
        self.assertEqual(self.fg.variables[VAR].split()[1], "1")

    def test_a_missing_variable_is_created_and_an_existing_one_is_updated_in_place(self):
        self.make_supervisor(SLOTS=2)
        self.sup.tick()
        first = self.fg.heartbeat_writes()
        self.assertEqual([r.method for r in first], ["PATCH", "POST"], "PATCH, then POST after the 404")
        self.assertTrue(first[0].path.endswith("/actions/variables/" + VAR))
        self.assertEqual(first[1].json["name"], VAR)
        self.clock.advance(61)
        self.sup.tick()
        later = self.fg.heartbeat_writes()[2:]
        self.assertEqual([r.method for r in later], ["PATCH"])
        self.assertEqual(self.fg.variables[VAR], "%d 2 0 0" % int(self.clock()))

    def test_the_heartbeat_is_refreshed_about_once_a_minute_not_on_every_tick(self):
        self.make_supervisor(SLOTS=2)
        self.drive(4, every=10)
        stamps = len([r for r in self.fg.heartbeat_writes() if r.method == "PATCH"])
        self.assertEqual(stamps, 1, "four ticks inside 40 s should write the heartbeat once")
        self.clock.advance(30)
        self.sup.tick()
        self.assertEqual(self.fg.variables[VAR], "%d 2 0 0" % int(self.clock()))

    def test_a_heartbeat_write_failure_does_not_crash_the_tick(self):
        self.make_supervisor(SLOTS=2)
        self.fg.unreachable = True
        self.sup.tick()
        self.fg.unreachable = False
        self.clock.advance(15)
        self.sup.tick()
        self.assertIn(VAR, self.fg.variables, "the heartbeat should be retried on the next tick")


class CapacityTests(fk.HarnessCase):
    def test_a_healthy_host_offers_all_its_slots(self):
        for slots in (1, 2):
            with self.subTest(slots=slots):
                self.build_world()
                sup = self.make_supervisor(SLOTS=slots)
                self.assertEqual(sup.capacity(), slots)

    def test_every_tripped_guard_offers_no_slots_and_says_so_in_the_heartbeat(self):
        for name, trip in GUARDS:
            with self.subTest(guard=name):
                self.build_world()
                sup = self.make_supervisor(SLOTS=2)
                trip(self)
                self.assertEqual(sup.capacity(), 0)
                sup.tick()
                self.assertTrue(re.match(r"^[0-9]+ 0( [0-9]+ [0-9]+)?$", self.fg.variables[VAR]) or self.fg.variables[VAR] == "0 0",
                                self.fg.variables[VAR])

    def test_runnerctl_pause_zeroes_capacity_and_the_heartbeat_until_resume(self):
        sup = self.make_supervisor(SLOTS=2)
        self.assertEqual(self.run_cli("pause"), 0)
        self.assertTrue(os.path.exists(self.paths.pause_flag))
        self.assertEqual(self.fg.variables[VAR], "%d 0" % int(self.clock()))
        self.assertEqual(sup.capacity(), 0)
        self.clock.advance(61)
        sup.tick()
        self.assertEqual(self.fg.variables[VAR], "%d 0 0 0" % int(self.clock()))
        self.assertEqual(self.run_cli("resume"), 0)
        self.assertFalse(os.path.exists(self.paths.pause_flag))
        self.assertEqual(sup.capacity(), 2)
        self.clock.advance(61)
        sup.tick()
        self.assertEqual(self.fg.variables[VAR], "%d 2 0 0" % int(self.clock()))


class PauseKeepsTheRunningCountTests(fk.HarnessCase):
    """`runnerctl pause` writes the heartbeat itself. While the supervisor's last state is recent it
    keeps the number of running jobs, so a paused host that is finishing one does not look dead."""

    def busy_host(self):
        self.make_supervisor(SLOTS=1)
        self.fg.set_queued(1)
        self.sup.tick()
        for rid in self.fg.runners:
            self.fg.set_runner(rid, status="online", busy=True)
        self.fg.set_queued(0)
        self.clock.advance(61)
        self.sup.tick()
        self.assertEqual(self.fg.variables[VAR], "%d 1 1 0" % int(self.clock()))

    def pause_after(self, seconds):
        self.clock.advance(seconds)
        self.assertEqual(self.run_cli("pause"), 0, self.last_err_text)
        return self.fg.variables[VAR]

    def test_pausing_a_busy_host_keeps_the_running_count(self):
        for age in (0, 30, 120):
            with self.subTest(state_age=age):
                self.build_world()
                self.busy_host()
                value = self.pause_after(age)
                self.assertEqual(value, "%d 0 1" % int(self.clock()))

    def test_pausing_without_a_state_file_claims_no_count(self):
        self.busy_host()
        os.remove(self.paths.state)
        self.assertEqual(self.pause_after(0), "%d 0" % int(self.clock()))

    def test_pausing_with_a_state_older_than_120_seconds_claims_no_count(self):
        self.busy_host()
        value = self.pause_after(121)
        self.assertEqual(value, "%d 0" % int(self.clock()))

    def test_pausing_with_a_state_that_has_no_usable_count_claims_none(self):
        now = int(fk.EPOCH)
        for name, text in (("not json", "{"), ("not an object", "[]"), ("no count", '{"updated": %d}' % now),
                           ("a string count", '{"updated": %d, "running": "1"}' % now)):
            with self.subTest(name):
                self.build_world()
                self.make_supervisor(SLOTS=1)
                self.touch(self.paths.state, text)
                self.assertEqual(self.pause_after(0), "%d 0" % int(self.clock()))


class StopTests(fk.HarnessCase):
    def test_stop_writes_exactly_zero_zero_and_creates_the_stop_flag(self):
        self.make_supervisor(SLOTS=2)
        self.assertEqual(self.run_cli("stop"), 0)
        self.assertEqual(self.fg.variables[VAR], "0 0")
        self.assertTrue(os.path.exists(self.paths.stop_flag))

    def test_a_plain_stop_leaves_running_vms_and_registrations_alone(self):
        self.make_supervisor(SLOTS=1)
        self.fg.set_queued(1)
        self.sup.tick()
        self.assertEqual(self.run_cli("stop"), 0)
        self.assertEqual(self.fc.deleted_vms(), [])
        self.assertEqual(len(self.fg.runners), 1)
        self.assertEqual(self.fg.deleted_runner_ids(), [])

    def test_a_stopped_supervisor_keeps_reporting_zero_zero_and_starts_nothing(self):
        self.make_supervisor(SLOTS=2)
        self.run_cli("stop")
        self.fg.set_queued(5)
        self.drive(3)
        self.assertEqual(self.fg.variables[VAR], "0 0")
        self.assertEqual(self.fc.tart_calls("clone"), [])

    def test_stop_now_deletes_this_hosts_vms_and_registrations_and_nothing_else(self):
        self.make_supervisor(SLOTS=2)
        mine = ["nostromo-ci-run-MINI1-s1-aaaa1111", "nostromo-ci-run-MINI1-s2-bbbb2222"]
        theirs = ["nostromo-ci-run-MINI2-s1-cccc3333", "nostromo-ci-run-MINI10-s1-dddd4444"]
        keep = ["macos-tahoe-base", "my-vm"]
        self.fc.vms += mine + theirs + keep
        mine_ids = [self.fg.add_runner("MINI1-s1-aaaa1111", "online", True),
                    self.fg.add_runner("MINI1-s2-bbbb2222", "offline")]
        other_ids = [self.fg.add_runner("MINI2-s1-cccc3333", "online"),
                     self.fg.add_runner("MINI10-s1-dddd4444", "online"),
                     self.fg.add_runner("manual-runner", "online")]
        self.assertEqual(self.run_cli("stop", "--now"), 0, self.last_err_text)
        self.assertEqual(sorted(self.fc.deleted_vms()), sorted(mine))
        for name in theirs + keep + [fk.IMAGE]:
            self.assertIn(name, self.fc.vms)
        self.assertEqual(sorted(self.fg.deleted_runner_ids()), sorted(mine_ids))
        for rid in other_ids:
            self.assertIn(rid, self.fg.runners)
        self.assertEqual(self.fg.variables[VAR], "0 0")
        self.assertTrue(os.path.exists(self.paths.stop_flag))

    def test_a_supervisor_exits_zero_after_writing_zero_zero_once_stopped_with_no_vms(self):
        self.make_supervisor(SLOTS=2)
        self.run_cli("stop")
        self.fg.variables.pop(VAR)
        self.assertEqual(self.sup.run(), 0)
        self.assertEqual(self.fg.variables[VAR], "0 0")

    def test_runnerctl_supervise_exits_zero_when_stopped(self):
        self.write_config(SLOTS=2)
        self.run_cli("stop")
        self.assertEqual(self.run_cli("supervise"), 0, self.last_err_text)
        self.assertEqual(self.fg.variables[VAR], "0 0")

    def test_a_plain_stop_lets_the_running_job_finish_then_the_supervisor_exits_zero(self):
        self.make_supervisor(SLOTS=1)
        self.fg.set_queued(1)
        self.sup.tick()
        proc = self.fc.spawned[0]
        vm = proc.vm
        rid = list(self.fg.runners)[0]
        self.fg.set_runner(rid, status="online", busy=True)
        self.fg.set_queued(3)
        self.run_cli("stop")
        seen = []

        def hook(n):
            seen.append((n, self.fc.deleted_vms()[:]))
            if n == 3:
                proc.exit(0)

        self.sleep.hook = hook
        self.assertEqual(self.sup.run(), 0)
        self.assertGreaterEqual(len(seen), 3)
        for n, deleted in seen[:2]:
            self.assertEqual(deleted, [], "the job was still running at sleep %d" % n)
        self.assertEqual(self.fc.deleted_vms(), [vm])
        self.assertEqual(len(self.fc.cloned_vms()), 1, "nothing new may start while stopping")
        self.assertIn(rid, self.fg.deleted_runner_ids())
        self.assertEqual(self.fg.variables[VAR], "0 0")


if __name__ == "__main__":
    unittest.main()
