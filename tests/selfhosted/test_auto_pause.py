"""The self-hosted macOS pool pauses itself after three failed VM starts in a row.

A start fails when starting raises, or when a VM goes away without its runner ever having been
online (stops and shutdowns excepted; a runner that already removed itself did run its job).

Run with:
    python3 -I -m unittest discover -s tests/selfhosted -v
"""

import os
import signal
import unittest

import selfhosted_fakes as fk
from selfhosted_fakes import sv

VAR = "SELF_HOSTED_MACOS_HB_MINI1"
AUTO = "auto: 3 VM starts failed in a row"
FLAG_TEXT = r"^auto: 3 VM starts failed in a row \(.+\); run runnerctl selftest, then runnerctl resume\n?$"
CLONE_FAILS = sv.Result(1, "", "no space left on device")
# Long base64, the shape of an encoded JIT config.
JIT_SHAPED = "eyJ" + "QWxhZGRpbjpvcGVuIHNlc2FtZQ" * 4


class AutoPauseCase(fk.HarnessCase):
    def begin(self, **over):
        """A supervisor with jobs always queued, after its first tick."""
        over.setdefault("SLOTS", "1")
        self.make_supervisor(**over)
        self.fg.set_queued(10)
        self.sup.tick()

    def tick_after(self, seconds=15):
        self.clock.advance(seconds)
        self.sup.tick()

    def current(self):
        live = self.fc.live_processes()
        self.assertTrue(live, "no VM is running")
        return live[-1]

    def runner_of(self, proc):
        name = proc.vm[len(sv.RUN_PREFIX):]
        return [rid for rid, r in self.fg.runners.items() if r["name"] == name][0]

    def die_offline(self):
        """The running VM exits before its runner ever came online."""
        self.current().exit(1)
        self.tick_after()

    def finish_after_removing_its_runner(self):
        """The runner ran a job and removed itself before the supervisor ever saw it online."""
        proc = self.current()
        del self.fg.runners[self.runner_of(proc)]
        proc.exit(0)
        self.tick_after()

    def runner_comes_online(self):
        self.fg.set_runner(self.runner_of(self.current()), status="online")
        self.tick_after()

    def flag(self):
        if not os.path.exists(self.paths.pause_flag):
            return None
        with open(self.paths.pause_flag, "r", encoding="utf-8") as f:
            return f.read()

    def assert_not_paused(self):
        self.assertIsNone(self.flag())

    def assert_auto_paused(self):
        text = self.flag()
        self.assertIsNotNone(text, "the pool did not pause itself")
        self.assertRegex(text, FLAG_TEXT)


class FailedStartsPauseThePoolTests(AutoPauseCase):
    def assert_paused_on_the_third_failing_tick(self):
        """For starts that raise: tick 1 has happened; one failure per tick with one slot."""
        self.tick_after()
        self.assert_not_paused()
        self.tick_after()
        self.assert_auto_paused()
        self.assertEqual(self.mode(self.paths.pause_flag), 0o600)
        epoch, slots = self.fg.variables[VAR].split()[:2]
        self.assertEqual((int(epoch), slots), (int(self.clock()), "0"), "the heartbeat must be written at once")
        self.assertIn(AUTO, self.log_text())
        clones = len(self.fc.cloned_vms())
        self.assertEqual(clones, 3)
        for _ in range(4):
            self.tick_after()
        self.assertEqual(len(self.fc.cloned_vms()), clones, "a paused pool must not keep trying")

    def test_three_failed_clones_in_a_row_pause_the_pool(self):
        self.fc.respond(("tart", "clone"), CLONE_FAILS)
        self.begin()
        self.assert_paused_on_the_third_failing_tick()

    def test_three_failed_runner_registrations_in_a_row_pause_the_pool(self):
        self.fg.jit_failures = 10
        self.begin()
        self.assert_paused_on_the_third_failing_tick()

    def test_three_failed_vm_launches_in_a_row_pause_the_pool(self):
        self.fc.spawn_error = OSError("tart vanished")
        self.begin()
        self.assert_paused_on_the_third_failing_tick()

    def test_with_two_slots_the_third_failure_pauses_before_a_fourth_clone(self):
        self.fc.respond(("tart", "clone"), CLONE_FAILS)
        self.begin(SLOTS=2)
        self.assert_not_paused()
        self.tick_after()
        self.assert_auto_paused()
        self.assertEqual(len(self.fc.cloned_vms()), 3)
        self.assertEqual(self.fg.variables[VAR].split()[1], "0")

    def test_three_vms_that_exit_without_coming_online_pause_the_pool(self):
        self.begin()
        self.die_offline()
        self.die_offline()
        self.assert_not_paused()
        self.die_offline()
        self.assert_auto_paused()
        self.assertEqual(self.fg.variables[VAR].split()[1], "0")
        self.tick_after()
        self.assertEqual(len(self.fc.spawned), 3)

    def test_three_idle_timeouts_of_vms_never_seen_online_pause_the_pool(self):
        self.begin(IDLE_TIMEOUT_MIN=3)
        for _ in range(3):
            self.assert_not_paused()
            self.tick_after(180)
        self.assert_auto_paused()
        self.assertEqual(len(self.fc.spawned), 3)

    def test_a_long_job_in_one_slot_does_not_hide_the_failures_of_the_other(self):
        self.begin(SLOTS=2)
        healthy = self.fc.spawned[0]
        self.fg.set_runner(self.runner_of(healthy), status="online", busy=True)
        for _ in range(3):
            self.assert_not_paused()
            self.die_offline()
        self.assert_auto_paused()
        self.assertIsNone(healthy.poll(), "pausing must not stop the running job")

    def test_vms_never_online_that_hit_the_job_time_limit_count_as_failures(self):
        self.begin(MAX_JOB_MINUTES=5, IDLE_TIMEOUT_MIN=60)
        for _ in range(3):
            self.assert_not_paused()
            self.tick_after(300)
        self.assert_auto_paused()


class WhatIsNotAFailureTests(AutoPauseCase):
    def test_a_runner_coming_online_starts_the_count_again(self):
        self.begin()
        self.die_offline()
        self.die_offline()
        self.runner_comes_online()
        self.current().exit(0)
        self.tick_after()
        self.die_offline()
        self.die_offline()
        self.assert_not_paused()
        self.die_offline()
        self.assert_auto_paused()

    def test_idle_timeouts_of_vms_that_were_online_are_not_failures(self):
        self.begin(IDLE_TIMEOUT_MIN=3)
        for _ in range(4):
            self.runner_comes_online()
            self.tick_after(180)
        self.assert_not_paused()
        self.assertEqual(len(self.fc.spawned), 5)

    def test_vms_whose_runner_removed_itself_are_not_failures(self):
        self.begin()
        for _ in range(4):
            self.finish_after_removing_its_runner()
        self.assert_not_paused()
        self.assertEqual(len(self.fc.spawned), 5)

    def test_a_runner_that_removed_itself_starts_the_count_again(self):
        self.begin()
        self.die_offline()
        self.die_offline()
        self.finish_after_removing_its_runner()
        self.die_offline()
        self.die_offline()
        self.assert_not_paused()
        self.die_offline()
        self.assert_auto_paused()


class ShutdownsAreNotFailuresTests(AutoPauseCase):
    """Each starts two failures deep, so one more counted teardown would pause the pool."""

    def two_failures(self, **over):
        self.begin(**over)
        self.die_offline()
        self.die_offline()
        self.assertEqual(len(self.fc.live_processes()), 1)

    def assert_shut_down_without_pausing(self):
        self.assertEqual(self.fc.live_processes(), [])
        self.assertEqual(len(self.fc.deleted_vms()), 3)
        self.assert_not_paused()

    def test_stop_now_is_not_a_failed_start(self):
        self.two_failures()
        self.touch(self.paths.stop_flag, "now\n")
        self.tick_after()
        self.assert_shut_down_without_pausing()

    def test_a_vm_ending_while_the_pool_drains_is_not_a_failed_start(self):
        for how in ("exits", "idle timeout"):
            with self.subTest(how=how):
                self.build_world()
                self.two_failures(IDLE_TIMEOUT_MIN=3)
                self.touch(self.paths.stop_flag, "drain\n")
                if how == "exits":
                    self.die_offline()
                else:
                    self.tick_after(180)
                self.assert_shut_down_without_pausing()

    def run_until_third_vm(self, then):
        """run(): two VMs die offline, then `then()` while the third is still booting."""
        self.make_supervisor(SLOTS=1)
        self.fg.set_queued(10)

        def hook(n):
            if n < 3:
                self.current().exit(1)
            elif n == 3:
                then()

        self.sleep.hook = hook
        self.assertEqual(self.sup.run(), 0)
        self.assertEqual(len(self.fc.spawned), 3)

    def test_sigterm_is_not_a_failed_start(self):
        self.run_until_third_vm(lambda: signal.getsignal(signal.SIGTERM)(signal.SIGTERM, None))
        self.assert_shut_down_without_pausing()

    def test_sigterm_in_the_middle_of_a_start_is_not_a_failed_start(self):
        def clone(_argv):
            if len(self.fc.tart_calls("clone")) == 3:
                signal.getsignal(signal.SIGTERM)(signal.SIGTERM, None)
            return CLONE_FAILS

        self.make_supervisor(SLOTS=1)
        self.fg.set_queued(10)
        self.fc.respond(("tart", "clone"), clone)
        self.assertEqual(self.sup.run(), 0)
        self.assertEqual(len(self.fc.tart_calls("clone")), 3)
        self.assert_not_paused()

    def test_the_supervisor_exiting_is_not_a_failed_start(self):
        self.run_until_third_vm(lambda: setattr(self.sup, "exit_requested", True))
        self.assert_shut_down_without_pausing()


class PauseFlagTests(AutoPauseCase):
    def auto_pause(self):
        self.fc.respond(("tart", "clone"), CLONE_FAILS)
        self.begin()
        self.tick_after()
        self.tick_after()
        self.assert_auto_paused()

    def test_an_operators_pause_is_never_overwritten(self):
        self.begin(SLOTS=2)
        self.current().exit(1)
        self.tick_after()
        self.touch(self.paths.pause_flag, "paused\n")
        for proc in self.fc.live_processes():
            proc.exit(1)
        self.tick_after()
        self.assertEqual(self.fc.live_processes(), [])
        self.assertEqual(self.flag(), "paused\n")

    def test_status_says_why_the_pool_paused_itself(self):
        self.auto_pause()
        self.assertEqual(self.run_cli("status"), 0, self.last_err_text)
        self.assertIn(self.flag().strip(), self.last_out_text)

    def test_status_shows_no_such_reason_for_an_operators_pause(self):
        self.write_config()
        self.assertEqual(self.run_cli("pause"), 0)
        self.assertEqual(self.run_cli("status"), 0, self.last_err_text)
        self.assertNotIn("auto:", self.last_out_text)

    def resume_after_auto_pause(self):
        self.auto_pause()
        self.assertEqual(self.run_cli("resume"), 0, self.last_err_text)
        self.assert_not_paused()

    def test_resume_clears_the_pause_and_vms_start_again(self):
        self.resume_after_auto_pause()
        self.fc.responders = []
        self.tick_after()
        self.assertEqual(len(self.fc.spawned), 1)

    def test_one_failure_after_resume_does_not_pause_again(self):
        self.resume_after_auto_pause()
        self.tick_after()
        self.assertEqual(len(self.fc.cloned_vms()), 4, "starting should have been tried again")
        self.assert_not_paused()

    def test_after_resume_it_takes_three_new_failures_to_pause_again(self):
        self.resume_after_auto_pause()
        self.tick_after()
        self.tick_after()
        self.assert_not_paused()
        self.tick_after()
        self.assert_auto_paused()
        self.assertEqual(len(self.fc.cloned_vms()), 6)

    def test_the_reason_is_one_line_and_holds_no_secret(self):
        case = self

        class LeakyError(OSError):
            def __str__(self):
                return "launch failed\n%s\n%s" % (fk.TOKEN, case.fg.issued_jits[-1])

        def leaky_clone():
            self.fc.respond(("tart", "clone"), sv.Result(1, "", "boom\n%s\n%s" % (fk.TOKEN, JIT_SHAPED)))

        def leaky_launch():
            self.fc.spawn_error = LeakyError()

        for name, break_starts in (("clone", leaky_clone), ("launch", leaky_launch)):
            with self.subTest(failure=name):
                self.build_world()
                break_starts()
                self.begin()
                self.tick_after()
                self.tick_after()
                self.assert_auto_paused()
                text = self.flag()
                self.assertEqual(len(text.strip().splitlines()), 1, text)
                for secret in [fk.TOKEN, JIT_SHAPED] + self.fg.issued_jits:
                    self.assertNotIn(secret, text)


if __name__ == "__main__":
    unittest.main()
