"""VM teardown and the single-use JIT file of the self-hosted macOS pool supervisor.

Every way a VM can end (job done, crash, failed start, MAX_JOB_MINUTES, idle) must delete the VM,
the runner registration and the JIT directory and free the slot; the JIT config is written 0600 in
a 0700 directory, handed to the VM read-only and deleted once the runner is online (or after 120 s).

Run with:
    python3 -I -m unittest discover -s tests/selfhosted -v
"""

import os
import unittest

import selfhosted_fakes as fk
from selfhosted_fakes import sv


class TeardownCase(fk.HarnessCase):
    def assert_torn_down(self, vm, rid):
        self.assertIn(["tart", "delete", vm], self.fc.calls)
        self.assertNotIn(vm, self.fc.vms)
        self.assertIn(rid, self.fg.deleted_runner_ids(), "the runner registration was not deleted")
        self.assertNotIn(rid, self.fg.runners)
        self.assertFalse(os.path.exists(self.jit_dir(vm)), "the JIT directory is still there")

    def assert_slot_is_free_again(self, first_vm):
        """With one slot, a freed slot is one a newly queued job can start a different VM in."""
        self.fg.set_queued(1)
        self.clock.advance(15)
        self.sup.tick()
        self.assertEqual(len(self.fc.spawned), 2)
        self.assertNotEqual(self.fc.spawned[1].vm, first_vm)
        self.assertIsNone(self.fc.spawned[1].poll())


class EndOfJobTests(TeardownCase):
    def test_a_vm_that_exits_cleanly_is_torn_down_and_its_slot_freed(self):
        vm, rid, proc = self.start_one()
        proc.exit(0)
        self.clock.advance(15)
        self.sup.tick()
        self.assert_torn_down(vm, rid)
        self.assert_slot_is_free_again(vm)

    def test_a_vm_that_crashes_is_torn_down_and_its_slot_freed(self):
        vm, rid, proc = self.start_one()
        proc.exit(137)
        self.clock.advance(15)
        self.sup.tick()
        self.assert_torn_down(vm, rid)
        self.assert_slot_is_free_again(vm)

    def test_a_runner_that_already_removed_itself_after_its_job_is_not_an_error(self):
        vm, rid, proc = self.start_one()
        del self.fg.runners[rid]  # an ephemeral runner deregisters itself when its job ends
        proc.exit(0)
        self.clock.advance(15)
        self.sup.tick()
        self.assertIn(["tart", "delete", vm], self.fc.calls)
        self.assertFalse(os.path.exists(self.jit_dir(vm)))
        self.assert_slot_is_free_again(vm)

    def test_a_failing_tart_delete_does_not_stop_the_rest_of_the_cleanup(self):
        vm, rid, proc = self.start_one()
        self.fc.respond(("tart", "delete"), sv.Result(1, "", "disk is busy"))
        proc.exit(0)
        self.clock.advance(15)
        self.sup.tick()
        self.assertIn(rid, self.fg.deleted_runner_ids())
        self.assertFalse(os.path.exists(self.jit_dir(vm)))

    def test_a_failing_registration_delete_does_not_stop_the_rest_of_the_cleanup(self):
        vm, rid, proc = self.start_one()
        self.fg.delete_runner_status = 500
        proc.exit(0)
        self.clock.advance(15)
        self.sup.tick()
        self.assertIn(["tart", "delete", vm], self.fc.calls)
        self.assertFalse(os.path.exists(self.jit_dir(vm)))
        self.assert_slot_is_free_again(vm)


class FailedStartTests(TeardownCase):
    def test_a_jitconfig_failure_after_the_clone_deletes_the_vm_and_frees_the_slot(self):
        self.make_supervisor(SLOTS=1)
        self.fg.set_queued(1)
        self.fg.jit_failures = 1
        self.sup.tick()
        vm = self.fc.cloned_vms()[0]
        self.assertIn(["tart", "delete", vm], self.fc.calls)
        self.assertNotIn(vm, self.fc.vms)
        self.assertEqual(self.fc.spawned, [])
        self.assertEqual(self.fg.runners, {})
        self.assertFalse(os.path.exists(self.jit_dir(vm)))
        self.clock.advance(15)
        self.sup.tick()  # the queue is unchanged: the slot is usable again
        self.assertEqual(len(self.fc.spawned), 1)
        self.assertNotEqual(self.fc.spawned[0].vm, vm)

    def test_a_failure_launching_the_vm_cleans_up_the_registration_and_jit_directory(self):
        self.make_supervisor(SLOTS=1)
        self.fg.set_queued(1)
        self.fc.spawn_error = OSError("tart vanished")
        self.sup.tick()
        vm = self.fc.cloned_vms()[0]
        self.assertIn(["tart", "delete", vm], self.fc.calls)
        self.assertNotIn(vm, self.fc.vms)
        self.assertEqual(self.fg.runners, {}, "the registration created for the failed VM leaked")
        self.assertEqual(len(self.fg.deleted_runner_ids()), 1)
        self.assertFalse(os.path.exists(self.jit_dir(vm)))
        self.fc.spawn_error = None
        self.clock.advance(15)
        self.sup.tick()
        self.assertEqual(len(self.fc.spawned), 1)

    def test_a_failed_clone_leaves_no_vm_registration_or_directory_behind(self):
        self.make_supervisor(SLOTS=1)
        self.fg.set_queued(1)
        self.fc.respond(("tart", "clone"), sv.Result(1, "", "no space left on device"))
        self.sup.tick()
        self.assertEqual(self.fc.spawned, [])
        self.assertEqual(self.fc.run_vms(), [])
        self.assertEqual(self.fg.runners, {})
        self.assertFalse(os.path.exists(self.paths.jit_root) and os.listdir(self.paths.jit_root))


class TimeLimitTests(TeardownCase):
    def test_a_vm_is_torn_down_after_max_job_minutes_even_while_its_runner_is_busy(self):
        vm, rid, proc = self.start_one()
        self.fg.set_runner(rid, status="online", busy=True)
        self.clock.advance(15)
        self.sup.tick()
        self.clock.advance(89 * 60)
        self.sup.tick()
        self.assertIsNone(proc.poll(), "89 minutes into a 90 minute limit the job must still run")
        self.assertEqual(self.fc.deleted_vms(), [])
        self.clock.advance(2 * 60)
        self.sup.tick()
        self.assertIsNotNone(proc.poll(), "the VM was left running past MAX_JOB_MINUTES")
        self.assert_torn_down(vm, rid)
        self.assert_slot_is_free_again(vm)

    def test_max_job_minutes_is_configurable(self):
        vm, rid, proc = self.start_one(MAX_JOB_MINUTES=5)
        self.fg.set_runner(rid, status="online", busy=True)
        self.clock.advance(15)
        self.sup.tick()
        self.clock.advance(6 * 60)
        self.sup.tick()
        self.assert_torn_down(vm, rid)

    def test_an_idle_vm_is_torn_down_after_idle_timeout_min(self):
        vm, rid, proc = self.start_one(IDLE_TIMEOUT_MIN=3)
        self.fg.set_runner(rid, status="online", busy=False)
        self.clock.advance(2 * 60)
        self.sup.tick()
        self.assertIsNone(proc.poll(), "idle for 2 of 3 minutes: still waiting for a job")
        self.assertEqual(self.fc.deleted_vms(), [])
        self.clock.advance(2 * 60)
        self.sup.tick()
        self.assertIsNotNone(proc.poll())
        self.assert_torn_down(vm, rid)
        self.assert_slot_is_free_again(vm)

    def test_a_vm_whose_runner_was_seen_busy_is_not_idle_killed(self):
        vm, rid, proc = self.start_one(IDLE_TIMEOUT_MIN=3)
        self.fg.set_runner(rid, status="online", busy=True)
        self.clock.advance(15)
        self.sup.tick()
        self.fg.set_runner(rid, busy=False)
        self.clock.advance(20 * 60)
        self.sup.tick()
        self.assertIsNone(proc.poll(), "a VM that took a job is bounded by MAX_JOB_MINUTES, not by idleness")
        self.assertEqual(self.fc.deleted_vms(), [])

    def test_a_runner_seen_busy_then_gone_is_still_not_idle_killed(self):
        vm, rid, proc = self.start_one(IDLE_TIMEOUT_MIN=3)
        self.fg.set_runner(rid, status="online", busy=True)
        self.clock.advance(15)
        self.sup.tick()
        del self.fg.runners[rid]
        self.clock.advance(20 * 60)
        self.sup.tick()
        self.assertIsNone(proc.poll())

    def test_a_github_outage_never_tears_down_a_vm_whose_job_may_be_running(self):
        vm, rid, proc = self.start_one(IDLE_TIMEOUT_MIN=3)
        self.fg.set_runner(rid, status="online", busy=True)
        self.sup.tick()
        self.fg.set_runner(rid, busy=False)
        self.fg.unreachable = True
        self.clock.advance(20 * 60)
        self.sup.tick()
        self.assertIsNone(proc.poll())
        self.assertEqual(self.fc.deleted_vms(), [])

    def test_a_failing_status_call_from_the_start_does_not_idle_kill_a_running_vm(self):
        vm, rid, proc = self.start_one(IDLE_TIMEOUT_MIN=3)
        self.fg.unreachable = True
        self.clock.advance(10 * 60)
        self.sup.tick()
        self.assertIsNone(proc.poll(), "the status was never read, so the VM is not known to be idle")
        self.assertEqual(self.fc.deleted_vms(), [])
        self.fg.unreachable = False
        self.sup.tick()
        self.assertIsNotNone(proc.poll(), "once the status reads idle, the idle timeout applies")
        self.assert_torn_down(vm, rid)


class JitFileTests(TeardownCase):
    def vm_and_jit(self, **over):
        vm, rid, proc = self.start_one(**over)
        return vm, rid, proc, os.path.join(self.tmpdir, "nostromo-ci", vm, "jit")

    def test_the_jit_config_is_written_where_the_vm_will_read_it_with_private_modes(self):
        vm, rid, _proc, path = self.vm_and_jit()
        self.assertTrue(os.path.isfile(path))
        self.assertEqual(self.mode(path), 0o600)
        self.assertEqual(self.mode(os.path.dirname(path)), 0o700)
        with open(path, "r", encoding="utf-8") as f:
            self.assertEqual(f.read().strip(), self.fg.jit_by_runner[rid])

    def test_the_vm_boots_headless_with_the_jit_directory_shared_read_only(self):
        vm, _rid, proc, path = self.vm_and_jit(NET="softnet")
        argv = proc.argv
        self.assertEqual(argv[:2], ["tart", "run"])
        self.assertIn("--no-graphics", argv)
        self.assertIn("--no-clipboard", argv)
        self.assertIn("--net-softnet", argv)
        self.assertIn("--dir=jit:%s:ro" % os.path.dirname(path), argv)
        self.assertEqual(argv[-1], vm)

    def test_without_softnet_the_vm_boots_on_plain_nat(self):
        _vm, _rid, proc, _path = self.vm_and_jit(NET="nat")
        self.assertNotIn("--net-softnet", proc.argv)
        self.assertIn("--no-graphics", proc.argv)
        self.assertIn("--no-clipboard", proc.argv)

    def test_the_jit_file_is_deleted_once_the_api_reports_the_runner_online(self):
        _vm, rid, _proc, path = self.vm_and_jit()
        self.clock.advance(20)
        self.sup.tick()
        self.assertTrue(os.path.exists(path), "the runner is not online yet")
        self.fg.set_runner(rid, status="online")
        self.clock.advance(15)
        self.sup.tick()
        self.assertFalse(os.path.exists(path))

    def test_the_jit_file_is_kept_until_120_seconds_when_the_runner_never_comes_online(self):
        _vm, _rid, proc, path = self.vm_and_jit()
        self.clock.advance(60)
        self.sup.tick()
        self.assertTrue(os.path.exists(path))
        self.clock.advance(59)
        self.sup.tick()
        self.assertTrue(os.path.exists(path), "deleted before the 120 second window ended")
        self.clock.advance(2)
        self.sup.tick()
        self.assertFalse(os.path.exists(path), "still there after 120 seconds")
        self.assertIsNone(proc.poll(), "deleting the file must not stop the VM")

    def test_the_jit_directory_is_removed_with_the_vm(self):
        vm, _rid, proc, path = self.vm_and_jit()
        proc.exit(0)
        self.clock.advance(15)
        self.sup.tick()
        self.assertFalse(os.path.exists(os.path.dirname(path)))


if __name__ == "__main__":
    unittest.main()
