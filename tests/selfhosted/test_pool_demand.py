"""How many VMs the self-hosted macOS pool starts for queued jobs when other hosts share the queue.

A queued job needs no new VM here when some pool runner is already waiting for it, on this host or
another; START_DELAY_S lets a host hold back until the demand has lasted.

Run with:
    python3 -I -m unittest discover -s tests/selfhosted -v
"""

import re
import unittest

import selfhosted_fakes as fk
from selfhosted_fakes import sv

OTHER = "KOBE-s1-0123abcd"


class DemandCase(fk.HarnessCase):
    def clones(self):
        return len(self.fc.cloned_vms())

    def tick_after(self, seconds):
        self.clock.advance(seconds)
        self.sup.tick()

    def tick_once_with(self, queued, runners=(), **over):
        """A fresh supervisor, `runners` as (name, status, busy), one tick; the number of VMs started."""
        over.setdefault("SLOTS", 2)
        self.make_supervisor(**over)
        for name, status, busy in runners:
            self.fg.add_runner(name, status, busy)
        self.fg.set_queued(queued)
        self.sup.tick()
        return self.clones()


class IdleRunnersElsewhereTests(DemandCase):
    def test_no_vm_starts_for_a_job_an_idle_runner_on_another_host_will_take(self):
        self.assertEqual(self.tick_once_with(1, [(OTHER, "online", False)]), 0)

    def test_only_the_jobs_beyond_the_idle_runners_get_a_vm(self):
        self.assertEqual(self.tick_once_with(2, [(OTHER, "online", False)]), 1)

    def test_every_idle_runner_elsewhere_takes_one_job(self):
        runners = [(OTHER, "online", False), ("KOBE_2-s2-deadbeef", "online", False)]
        self.assertEqual(self.tick_once_with(3, runners), 1)

    def test_a_busy_or_offline_runner_elsewhere_takes_no_job(self):
        for status, busy in (("online", True), ("offline", False)):
            with self.subTest(status=status, busy=busy):
                self.build_world()
                self.assertEqual(self.tick_once_with(1, [(OTHER, status, busy)]), 1)

    def test_runners_not_named_like_a_pool_runner_are_ignored(self):
        names = ("manual-runner", "KOBE-s3-0123abcd", "KOBE-s1-0123ABCD", "KOBE-s1-0123abc",
                 "KOBE-s1-0123abcde", "kobe-s1-0123abcd", "KOBE-1-0123abcd", "my-KOBE-s1-0123abcd",
                 "KOBE-s1-0123abcd-old", "K" * 33 + "-s1-0123abcd")
        for name in names:
            with self.subTest(name=name):
                self.build_world()
                self.assertEqual(self.tick_once_with(1, [(name, "online", False)]), 1)

    def test_an_unreadable_runner_list_starts_nothing_says_so_and_recovers(self):
        self.make_supervisor(SLOTS=2)
        self.sup.tick()  # the start-up prune is done before the outage
        self.fg.runner_list_status = 500
        self.fg.set_queued(2)
        logged = len(self.log_text())
        self.tick_after(15)
        self.assertEqual(self.clones(), 0)
        self.assertRegex(self.log_text()[logged:], r"(?i)runner")
        self.fg.runner_list_status = None
        self.tick_after(15)
        self.assertEqual(self.clones(), 2)

    def test_a_warm_pool_starts_its_vms_whatever_runs_elsewhere(self):
        self.assertEqual(self.tick_once_with(1, [(OTHER, "online", False)], WARM=1), 2)


class OwnRunnersTests(DemandCase):
    def one_online_vm(self, busy):
        self.make_supervisor(SLOTS=2)
        self.fg.set_queued(1)
        self.sup.tick()
        self.assertEqual(self.clones(), 1)
        rid = list(self.fg.runners)[0]
        self.fg.set_runner(rid, status="online", busy=busy)
        return rid

    def test_this_hosts_idle_runner_is_counted_once(self):
        self.one_online_vm(busy=False)
        self.fg.set_queued(2)
        self.tick_after(15)
        self.assertEqual(self.clones(), 2, "one of the two jobs has no runner waiting for it")

    def test_this_hosts_runner_that_already_took_a_job_is_not_counted_as_waiting(self):
        rid = self.one_online_vm(busy=True)
        self.fg.set_queued(0)
        self.tick_after(15)
        self.fg.set_runner(rid, busy=False)  # job over, the VM has not exited yet
        self.fg.set_queued(1)
        self.tick_after(15)
        self.assertEqual(self.clones(), 2)

    def test_own_and_other_idle_runners_both_cover_queued_jobs(self):
        self.one_online_vm(busy=False)
        self.fg.add_runner(OTHER, "online", False)
        self.fg.set_queued(2)
        self.tick_after(15)
        self.assertEqual(self.clones(), 1)


class StartDelayTests(DemandCase):
    def queued_since_now(self, delay):
        self.make_supervisor(SLOTS=1, START_DELAY_S=delay)
        self.fg.set_queued(1)
        self.sup.tick()

    def test_no_vm_starts_before_the_demand_has_lasted_the_delay(self):
        self.queued_since_now(60)
        self.assertEqual(self.clones(), 0)
        for step in (15, 15, 15, 14):
            self.tick_after(step)
        self.assertEqual(self.clones(), 0, "59 s of demand is not yet 60")

    def test_a_vm_starts_once_the_demand_has_lasted_the_delay(self):
        self.queued_since_now(60)
        for _ in range(3):
            self.tick_after(15)
        self.assertEqual(self.clones(), 0)
        self.tick_after(15)
        self.assertEqual(self.clones(), 1)

    def test_demand_that_goes_away_restarts_the_delay(self):
        self.queued_since_now(60)
        self.fg.set_queued(0)
        self.tick_after(30)
        self.fg.set_queued(1)
        self.tick_after(15)        # demand is back, 45 s after it first appeared
        self.tick_after(45)        # 90 s after it first appeared, 45 s since it came back
        self.assertEqual(self.clones(), 0)
        self.tick_after(15)
        self.assertEqual(self.clones(), 1)

    def test_demand_seen_before_a_pause_does_not_count_after_it(self):
        self.queued_since_now(60)
        self.touch(self.paths.pause_flag, "paused\n")
        self.tick_after(45)
        self.run_cli("resume")
        self.tick_after(30)
        self.assertEqual(self.clones(), 0, "75 s after the demand first appeared, but it was paused")
        self.tick_after(60)
        self.assertEqual(self.clones(), 1)

    def test_an_idle_runner_elsewhere_ends_the_demand_and_restarts_the_delay(self):
        self.queued_since_now(60)
        rid = self.fg.add_runner(OTHER, "online", False)
        self.tick_after(30)
        del self.fg.runners[rid]
        self.tick_after(15)
        self.tick_after(45)
        self.assertEqual(self.clones(), 0)
        self.tick_after(15)
        self.assertEqual(self.clones(), 1)

    def test_without_the_setting_a_vm_starts_at_once(self):
        self.assertEqual(self.tick_once_with(1, SLOTS=1), 1)

    def test_a_delay_of_zero_starts_at_once(self):
        self.assertEqual(self.tick_once_with(1, SLOTS=1, START_DELAY_S=0), 1)

    def test_a_warm_pool_does_not_wait(self):
        self.assertEqual(self.tick_once_with(0, SLOTS=2, WARM=1, START_DELAY_S=600), 2)


class StartDelaySettingTests(fk.HarnessCase):
    def test_the_delay_may_be_anything_from_0_to_600_seconds(self):
        for value in ("0", "60", "600"):
            with self.subTest(value=value):
                sv.Config(self.config_values(START_DELAY_S=value))

    def test_a_delay_outside_that_range_or_not_a_number_is_rejected(self):
        for value in ("601", "-1", "x", ""):
            with self.subTest(value=value):
                with self.assertRaises(sv.ConfigError) as caught:
                    sv.Config(self.config_values(START_DELAY_S=value))
                self.assertIn("START_DELAY_S", str(caught.exception))
                self.assertNotIn("unknown", str(caught.exception))

    def test_doctor_shows_the_delay_on_the_config_line(self):
        for over, shown in (({}, "0"), ({"START_DELAY_S": 45}, "45")):
            with self.subTest(shown=shown):
                self.build_world()
                self.write_config(**over)
                self.run_cli("doctor")
                lines = [l for l in self.last_out_text.splitlines() if re.match(r"^\S+\s+config ", l)]
                self.assertEqual(len(lines), 1, self.last_out_text)
                self.assertRegex(lines[0], r"START_DELAY_S[ =:]+%s\b" % shown)

    def test_init_writes_the_default_delay_into_the_config(self):
        code = self.run_cli("init", "--repo", fk.REPO, "--host-id", fk.HOST, "--image", fk.IMAGE)
        self.assertEqual(code, 0, self.last_err_text)
        self.assertIn("START_DELAY_S=0", self.read_config().splitlines())


if __name__ == "__main__":
    unittest.main()
