"""The running and queued job counts in the heartbeat of the self-hosted macOS pool.

`SELF_HOSTED_MACOS_HB_<HOST_ID>` is `"<epoch> <slots> <running> <queued>"` while the last successful
queue poll is at most 120 s old and complete, else `"<epoch> <slots> <running>"` (queue unknown); a
stopped pool writes `"0 0"`.

Run with:
    python3 -I -m unittest discover -s tests/selfhosted -v
"""

import unittest

import selfhosted_fakes as fk
from selfhosted_fakes import sv
from test_slots_and_guards import GUARDS

VAR = "SELF_HOSTED_MACOS_HB_MINI1"
TICK_S = 15


class HeartbeatCase(fk.HarnessCase):
    def heartbeat(self):
        return self.fg.variables[VAR]

    def now(self):
        return int(self.clock())

    def tick_after(self, seconds):
        self.clock.advance(seconds)
        self.sup.tick()

    def all_slots_busy(self, slots=1):
        self.make_supervisor(SLOTS=slots)
        self.fg.set_queued(slots)
        self.sup.tick()
        self.assertEqual(len(self.fc.live_processes()), slots)
        for rid in self.fg.runners:
            self.fg.set_runner(rid, status="online", busy=True)
        self.fg.set_queued(0)


class CountTests(HeartbeatCase):
    def test_queued_is_the_pool_wide_number_of_queued_jobs_not_capped_by_this_hosts_slots(self):
        self.make_supervisor(SLOTS=1)
        self.fg.set_queued(7)
        self.sup.tick()
        self.assertEqual(self.heartbeat(), "%d 1 0 7" % self.now())

    def test_running_counts_only_the_vms_whose_runner_took_a_job(self):
        self.make_supervisor(SLOTS=2)
        self.fg.set_queued(2)
        self.sup.tick()
        self.assertEqual(self.heartbeat(), "%d 2 0 2" % self.now(), "two VMs booting: nothing is running yet")
        busy, idle = sorted(self.fg.runners)
        self.fg.set_runner(busy, status="online", busy=True)
        self.fg.set_runner(idle, status="online", busy=False)
        self.fg.set_queued(0)
        self.tick_after(61)
        self.assertEqual(self.heartbeat(), "%d 2 1 0" % self.now())

    def test_running_drops_when_the_vm_of_a_finished_job_is_gone(self):
        self.all_slots_busy(2)
        self.tick_after(61)
        self.assertEqual(self.heartbeat(), "%d 2 2 0" % self.now())
        self.fc.live_processes()[0].exit(0)
        self.tick_after(61)
        self.assertEqual(self.heartbeat(), "%d 2 1 0" % self.now())

    def test_a_queue_that_was_only_partly_read_is_left_out_instead_of_undercounted(self):
        self.make_supervisor(SLOTS=1)
        self.fg.set_queued(3)
        self.fg.unlisted_runs = 1
        self.sup.tick()
        self.assertEqual(self.heartbeat(), "%d 1 0" % self.now())
        self.assertEqual(len(self.fc.spawned), 1, "the jobs it did see still get a VM")
        self.fg.unlisted_runs = 0
        self.tick_after(61)
        self.assertEqual(self.heartbeat(), "%d 1 0 3" % self.now())

    def test_a_huge_queue_still_fits_the_heartbeats_five_digits(self):
        self.make_supervisor(SLOTS=1)
        self.touch(self.paths.pause_flag, "paused\n")
        self.fg.set_queued(100001)
        self.sup.tick()
        self.assertEqual(self.heartbeat(), "%d 0 0 99999" % self.now())

    def test_a_warm_pool_reports_the_counts_too(self):
        self.make_supervisor(SLOTS=2, WARM=1)
        self.fg.set_queued(3)
        self.sup.tick()
        self.assertEqual(self.heartbeat(), "%d 2 0 3" % self.now())


class FreshnessTests(HeartbeatCase):
    def good_poll_then_outage(self):
        self.make_supervisor(SLOTS=2)
        self.fg.set_queued(5)
        self.sup.tick()
        self.fg.queue_down = True

    def test_the_last_good_counts_are_reported_for_up_to_120_seconds(self):
        self.good_poll_then_outage()
        for age in (60, 120):
            self.tick_after(60)
            self.assertEqual(self.heartbeat(), "%d 2 0 5" % self.now(), "last good poll %d s ago" % age)

    def test_counts_older_than_120_seconds_are_left_out(self):
        self.good_poll_then_outage()
        self.tick_after(61)
        self.assertEqual(self.heartbeat(), "%d 2 0 5" % self.now())
        self.tick_after(60)
        self.assertEqual(self.heartbeat(), "%d 2 0" % self.now(), "failed polls must not keep old counts fresh")

    def test_a_pool_that_never_read_the_queue_reports_no_counts(self):
        self.make_supervisor(SLOTS=2)
        self.fg.queue_down = True
        self.sup.tick()
        self.assertEqual(self.heartbeat(), "%d 2 0" % self.now())

    def test_the_counts_return_once_the_queue_can_be_read_again(self):
        self.good_poll_then_outage()
        self.tick_after(61)
        self.tick_after(60)
        self.fg.queue_down = False
        self.fg.set_queued(4)
        self.tick_after(60)
        self.assertEqual(self.heartbeat(), "%d 2 0 4" % self.now())

    def test_a_stopped_pool_writes_exactly_zero_zero_even_with_fresh_counts(self):
        self.all_slots_busy()
        self.tick_after(TICK_S)
        self.assertEqual(self.run_cli("stop"), 0)
        self.tick_after(61)
        self.assertEqual(self.heartbeat(), "0 0")


class BusyHostWithAnUnknownQueueTests(HeartbeatCase):
    """A host that offers no slots and cannot read the queue must still say that it is running a job,
    or the watchdog takes it for dead and cancels the run."""

    def assert_still_working(self, make_queue_unknown, ticks):
        trips = dict(GUARDS)
        for guard in ("pause flag", "load average above LOAD_MAX"):
            with self.subTest(guard=guard):
                self.build_world()
                self.all_slots_busy()
                self.tick_after(61)
                trips[guard](self)
                make_queue_unknown()
                for _ in range(ticks):
                    self.tick_after(61)
                value = self.heartbeat()
                self.assertEqual(value, "%d 0 1" % self.now())
                self.assertIs(fk.trust.pool_working({VAR: value}, self.now()), True)

    def test_a_paused_or_guarded_busy_host_reports_its_job_when_the_queue_is_down(self):
        def down():
            self.fg.queue_down = True

        self.assert_still_working(down, ticks=3)  # 183 s without a good poll

    def test_a_paused_or_guarded_busy_host_reports_its_job_when_the_queue_is_only_partly_read(self):
        def partial():
            self.fg.unlisted_runs = 1

        self.assert_still_working(partial, ticks=1)


class PollingWithoutAFreeSlotTests(HeartbeatCase):
    def test_with_every_slot_busy_a_due_heartbeat_carries_a_newly_read_queue_count(self):
        self.all_slots_busy()
        self.tick_after(TICK_S)
        self.fg.set_queued(4)
        self.tick_after(61)
        self.assertEqual(self.heartbeat(), "%d 1 1 4" % self.now())

    def test_with_every_slot_busy_the_queue_is_read_about_once_a_minute(self):
        self.all_slots_busy()
        before = self.fg.queue_polls()
        for _ in range(40):  # ten minutes
            self.tick_after(TICK_S)
        polls = self.fg.queue_polls() - before
        self.assertTrue(9 <= polls <= 11, "%d polls in ten minutes" % polls)

    def test_a_paused_or_guarded_pool_still_reports_the_queue(self):
        for name, trip in GUARDS:
            if name == "stop flag":
                continue
            with self.subTest(guard=name):
                self.build_world()
                self.make_supervisor(SLOTS=2)
                trip(self)
                self.fg.set_queued(3)
                self.sup.tick()
                self.assertEqual(self.heartbeat(), "%d 0 0 3" % self.now())
                self.fg.set_queued(6)
                self.tick_after(61)
                self.assertEqual(self.heartbeat(), "%d 0 0 6" % self.now())
                self.assertEqual(self.fc.tart_calls("clone"), [])

    def test_a_paused_pool_reads_the_queue_about_once_a_minute(self):
        self.make_supervisor(SLOTS=2)
        self.touch(self.paths.pause_flag, "paused\n")
        for _ in range(40):
            self.sup.tick()
            self.clock.advance(TICK_S)
        polls = self.fg.queue_polls()
        self.assertTrue(9 <= polls <= 11, "%d polls in ten minutes" % polls)

    def test_a_stopped_pool_does_not_read_the_queue(self):
        self.all_slots_busy()
        self.touch(self.paths.stop_flag, "drain\n")
        before = self.fg.queue_polls()
        for _ in range(20):
            self.tick_after(TICK_S)
        self.assertEqual(self.fg.queue_polls(), before)


class PollBudgetTests(HeartbeatCase):
    """100 active runs make one poll cost 102 API calls: at 3000 an hour, 122.4 s apart."""

    SPACING_S = 102 * 3600.0 / sv.QUEUE_API_BUDGET_PER_HOUR

    def many_runs(self):
        for run_id in range(101, 201):
            self.fg.add_run("in_progress", run_id,
                            [{"id": run_id, "status": "in_progress", "labels": ["other"]}])

    def poll_times(self, ticks):
        times = []
        seen = self.fg.queue_polls()
        for _ in range(ticks):
            self.tick_after(TICK_S)
            if self.fg.queue_polls() > seen:
                seen = self.fg.queue_polls()
                times.append(self.clock())
        return times

    def assert_within_budget(self, times):
        self.assertGreaterEqual(len(times), 3, "the queue should still be read: %r" % times)
        gaps = [b - a for a, b in zip(times, times[1:])]
        self.assertGreaterEqual(min(gaps), self.SPACING_S, "polls came too close together: %r" % gaps)

    def test_the_heartbeat_never_reads_the_queue_more_often_than_the_budget_allows(self):
        self.all_slots_busy()
        self.tick_after(TICK_S)
        self.many_runs()
        self.assert_within_budget(self.poll_times(48))

    def test_a_failed_poll_counts_against_the_budget_too(self):
        self.make_supervisor(SLOTS=2)
        self.many_runs()
        self.fg.failing_jobs.add(200)  # the last call of every poll fails
        self.assert_within_budget(self.poll_times(48))


if __name__ == "__main__":
    unittest.main()
