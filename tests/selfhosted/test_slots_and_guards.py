"""Slot limits, start guards and on-demand starts of the self-hosted macOS pool supervisor.

Behavioural: a fake host (Tart, security, sysctl), a fake GitHub API and a fake clock drive
`Supervisor.tick()` and `runnerctl`; nothing touches the real machine.

Run with:
    python3 -I -m unittest discover -s tests/selfhosted -v
"""

import os
import unittest

import selfhosted_fakes as fk
from selfhosted_fakes import sv


class SlotLimitTests(fk.HarnessCase):
    def drive_queue(self, slots, ticks=30, finish_every=None):
        """Run `ticks` passes with 10 jobs always queued; return the peak number of running VMs."""
        self.make_supervisor(SLOTS=slots)
        self.fg.set_queued(10)
        peak = 0
        for n in range(1, ticks + 1):
            self.sup.tick()
            peak = max(peak, len(self.fc.run_vms()), len(self.fc.live_processes()))
            if finish_every and n % finish_every == 0 and self.fc.live_processes():
                proc = self.fc.live_processes()[0]
                # The job ran: an ephemeral runner removes itself, so this is not a failed start.
                name = proc.vm[len(sv.RUN_PREFIX):]
                for rid in [r for r, v in self.fg.runners.items() if v["name"] == name]:
                    del self.fg.runners[rid]
                proc.exit(0)
            self.clock.advance(15)
        return peak

    def test_two_slots_never_run_more_than_two_vms_however_many_jobs_are_queued(self):
        self.assertEqual(self.drive_queue(2), 2)

    def test_one_slot_never_runs_more_than_one_vm(self):
        self.assertEqual(self.drive_queue(1), 1)

    def test_finished_vms_free_their_slots_for_the_queue_but_the_cap_still_holds(self):
        peak = self.drive_queue(2, ticks=30, finish_every=3)
        self.assertEqual(peak, 2)
        self.assertGreater(len(self.fc.cloned_vms()), 2, "freed slots should be refilled from the queue")

    def test_one_queued_job_gets_one_vm_not_one_per_free_slot(self):
        self.make_supervisor(SLOTS=2)
        self.fg.set_queued(1)
        self.drive(4)
        self.assertEqual(len(self.fc.cloned_vms()), 1)

    def test_config_rejects_more_than_two_slots(self):
        for slots in ("3", "4", "99"):
            with self.subTest(slots=slots):
                with self.assertRaises(sv.ConfigError):
                    sv.Config(self.config_values(SLOTS=slots))

    def test_config_rejects_zero_and_non_numeric_slots(self):
        for slots in ("0", "two", "-1", ""):
            with self.subTest(slots=slots):
                with self.assertRaises(sv.ConfigError):
                    sv.Config(self.config_values(SLOTS=slots))

    def test_config_accepts_one_and_two_slots(self):
        for slots, expected in (("1", 1), ("2", 2)):
            with self.subTest(slots=slots):
                self.assertEqual(sv.Config(self.config_values(SLOTS=slots)).slots, expected)

    def test_doctor_fails_a_config_with_three_slots(self):
        self.write_config(SLOTS=3)
        code = self.run_cli("doctor")
        out = self.last_out_text
        self.assertEqual(code, 1, out)
        self.assertTrue(any(line.startswith("FAIL") for line in out.splitlines()), out)
        self.assertIn("SLOTS", out)

    def test_doctor_accepts_one_and_two_slots(self):
        for slots in ("1", "2"):
            with self.subTest(slots=slots):
                self.build_world()
                self.write_config(SLOTS=slots)
                code = self.run_cli("doctor")
                self.assertEqual(code, 0, self.last_out_text)

    def test_supervise_refuses_three_slots_and_starts_nothing(self):
        self.write_config(SLOTS=3)
        self.fg.set_queued(5)
        code = self.run_cli("supervise")
        self.assertEqual(code, 1)
        self.assertNotIn("tart", self.fc.tools_called())
        self.assertNotIn("launchctl", self.fc.tools_called())
        self.assertEqual(self.fc.spawned, [])
        self.assertEqual(self.fg.runners, {})

    def test_init_refuses_three_slots_and_writes_no_config(self):
        code = self.run_cli("init", "--repo", fk.REPO, "--host-id", fk.HOST, "--image", fk.IMAGE,
                            "--slots", "3")
        self.assertEqual(code, 1)
        self.assertFalse(os.path.exists(self.paths.config))


def _low_disk(t):
    t.free_gb = 39.0


def _pause(t):
    t.touch(t.paths.pause_flag, "paused\n")


def _stop(t):
    t.touch(t.paths.stop_flag, "drain\n")


def _memory_warn(t):
    t.fc.pressure = "2"


def _memory_critical(t):
    t.fc.pressure = "4"


def _memory_unreadable(t):
    t.fc.pressure = None


def _high_load(t):
    t.load5 = 8.5


GUARDS = (
    ("free disk below MIN_FREE_GB", _low_disk),
    ("pause flag", _pause),
    ("stop flag", _stop),
    ("memory pressure warn", _memory_warn),
    ("memory pressure critical", _memory_critical),
    ("memory pressure unreadable", _memory_unreadable),
    ("load average above LOAD_MAX", _high_load),
)


class StartGuardTests(fk.HarnessCase):
    def test_a_healthy_host_starts_vms_for_queued_jobs(self):
        self.make_supervisor(SLOTS=2)
        self.fg.set_queued(5)
        self.sup.tick()
        self.assertEqual(len(self.fc.cloned_vms()), 2)

    def test_no_vm_is_cloned_while_any_guard_is_tripped(self):
        for name, trip in GUARDS:
            with self.subTest(guard=name):
                self.build_world()
                self.make_supervisor(SLOTS=2)
                trip(self)
                self.fg.set_queued(5)
                self.drive(4)
                self.assertEqual(self.fc.tart_calls("clone"), [])
                self.assertEqual(self.fc.spawned, [])

    def test_guards_trip_only_past_their_limit(self):
        """Exactly MIN_FREE_GB of free disk, exactly LOAD_MAX of load and normal pressure all start VMs."""
        self.make_supervisor(SLOTS=2, MIN_FREE_GB=40, LOAD_MAX=8)
        self.free_gb = 40.0
        self.load5 = 8.0
        self.fg.set_queued(5)
        self.sup.tick()
        self.assertEqual(len(self.fc.cloned_vms()), 2)

    def test_starts_resume_once_the_guard_clears(self):
        self.make_supervisor(SLOTS=2)
        _pause(self)
        self.fg.set_queued(5)
        self.sup.tick()
        self.assertEqual(self.fc.tart_calls("clone"), [])
        self.run_cli("resume")
        self.clock.advance(15)
        self.sup.tick()
        self.assertEqual(len(self.fc.cloned_vms()), 2)

    def test_tripping_a_guard_never_tears_down_running_vms(self):
        for name, trip in GUARDS:
            with self.subTest(guard=name):
                self.build_world()
                self.make_supervisor(SLOTS=2)
                self.fg.set_queued(2)
                self.sup.tick()
                self.assertEqual(len(self.fc.live_processes()), 2)
                for rid in self.fg.runners:
                    self.fg.set_runner(rid, status="online", busy=True)
                self.clock.advance(15)
                self.sup.tick()
                trip(self)
                self.fg.set_queued(5)
                self.drive(4)
                self.assertEqual(len(self.fc.live_processes()), 2, "a guard must not stop a running VM")
                self.assertEqual(self.fc.deleted_vms(), [])
                self.assertEqual(len(self.fg.runners), 2)
                self.assertEqual(len(self.fc.cloned_vms()), 2, "and must not start more")


class OnDemandTests(fk.HarnessCase):
    def test_no_vm_starts_without_a_queued_job_on_the_label(self):
        self.make_supervisor(SLOTS=2, WARM=0)
        self.drive(6)
        self.assertEqual(self.fc.tart_calls("clone"), [])
        self.assertEqual(self.fg.runners, {})

    def test_a_queued_job_for_another_label_does_not_start_a_vm(self):
        self.make_supervisor(SLOTS=2, WARM=0)
        self.fg.set_queued(3, label="ubuntu-latest")
        self.drive(3)
        self.assertEqual(self.fc.tart_calls("clone"), [])

    def test_a_job_queued_inside_an_in_progress_run_starts_a_vm(self):
        self.make_supervisor(SLOTS=2, WARM=0)
        self.fg.add_run("in_progress", 7, [{"id": 70, "status": "queued", "labels": [fk.LABEL]},
                                           {"id": 71, "status": "in_progress", "labels": [fk.LABEL]}])
        self.sup.tick()
        self.assertEqual(len(self.fc.cloned_vms()), 1)

    def test_an_unreachable_github_starts_nothing_and_does_not_crash_the_tick(self):
        self.make_supervisor(SLOTS=2)
        self.fg.set_queued(3)
        self.fg.unreachable = True
        self.drive(3)
        self.assertEqual(self.fc.tart_calls("clone"), [])

    def test_warm_mode_starts_vms_without_any_queued_job(self):
        self.make_supervisor(SLOTS=2, WARM=1)
        self.sup.tick()
        self.assertEqual(len(self.fc.cloned_vms()), 2)
        self.assertEqual(len(self.fc.live_processes()), 2)

    def test_warm_mode_still_respects_the_guards(self):
        self.make_supervisor(SLOTS=2, WARM=1)
        _low_disk(self)
        self.drive(3)
        self.assertEqual(self.fc.tart_calls("clone"), [])


class QueuePollBackoffTests(fk.HarnessCase):
    def run_listings(self):
        return len(self.fg.requests_to("GET", r"/actions/runs$"))

    def test_many_active_runs_slow_the_queue_poll_to_stay_under_the_hourly_budget(self):
        self.make_supervisor(SLOTS=2)
        for run_id in range(1, 19):
            self.fg.add_run("in_progress", run_id, [{"id": run_id, "status": "in_progress", "labels": ["x"]}])
        self.sup.tick()
        after_first = self.run_listings()
        calls = self.fg.requests_to("GET", r"/actions/runs")
        self.assertGreater(len(calls), 18)
        self.clock.advance(15)
        self.sup.tick()
        self.assertEqual(self.run_listings(), after_first, "20 calls an hour-budget of 3000 means about 24 s apart")
        self.clock.advance(15)
        self.sup.tick()
        self.assertGreater(self.run_listings(), after_first)

    def test_a_quiet_repo_is_polled_every_tick(self):
        self.make_supervisor(SLOTS=2)
        self.sup.tick()
        self.clock.advance(15)
        self.sup.tick()
        self.assertEqual(self.run_listings(), 4)


if __name__ == "__main__":
    unittest.main()
