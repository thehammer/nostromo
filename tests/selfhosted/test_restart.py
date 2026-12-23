"""`runnerctl restart` and the 2-VM cap around `selftest` / `image verify` / `image build`.

A supervisor reads its config once, so a restart must replace the process after the running jobs
finish. The verify and build commands each boot a macOS VM and may not do so beside live pool VMs.

Run with:
    python3 -I -m unittest discover -s tests/selfhosted -v
"""

import os
import unittest

import selfhosted_fakes as fk
from selfhosted_fakes import sv

NEW_IMAGE = "nostromo-ci-xcode-26.5-20260301"
SERVICE = "gui/501/dev.nostromo.ci-runner-supervisor"
RUNNING = sv.Result(0, "state = running\n")


class RestartTests(fk.HarnessCase):
    def setUp(self):
        super().setUp()
        self.fc.vms.append(NEW_IMAGE)
        self.fc.respond(("launchctl", "print"), RUNNING)

    def installed(self, **over):
        self.make_supervisor(**over)
        self.assertEqual(self.run_cli("install-agent"), 0, self.last_err_text)

    def kickstarts(self):
        return [a for a in self.fc.calls if a[:2] == ["launchctl", "kickstart"]]

    def test_stop_then_start_does_not_replace_a_running_supervisor(self):
        self.installed(SLOTS=1)
        self.assertEqual(self.run_cli("stop"), 0)
        self.assertEqual(self.run_cli("start"), 0, self.last_err_text)
        self.assertNotIn("-k", [a for call in self.kickstarts() for a in call])
        self.assertIn("runnerctl restart", self.last_out_text)

    def test_restart_waits_for_the_running_job_then_replaces_the_supervisor_and_it_rereads_config(self):
        self.installed(SLOTS=1)
        self.fg.set_queued(1)
        self.sup.tick()
        proc = self.fc.spawned[0]
        rid = list(self.fg.runners)[0]
        self.fg.set_runner(rid, status="online", busy=True)
        self.fg.set_queued(0)
        self.assertEqual(self.run_cli("use-image", NEW_IMAGE), 0)
        self.assertIn("runnerctl restart", self.last_out_text)
        order = []

        def hook(n):
            self.sup.tick()
            order.append((n, bool(self.kickstarts())))
            if n == 2:
                proc.exit(0)

        self.sleep.hook = hook
        self.assertEqual(self.run_cli("restart"), 0, self.last_err_text)
        self.assertTrue(order and not any(k for _n, k in order), "kickstart ran before the drain ended")
        self.assertEqual(self.fc.deleted_vms(), [proc.vm])
        self.assertEqual(self.kickstarts(), [["launchctl", "kickstart", "-k", SERVICE]])
        self.assertFalse(os.path.exists(self.paths.stop_flag))
        self.assertEqual(self.fg.variables["SELF_HOSTED_MACOS_HB_MINI1"], "0 0")
        # The replacement process (`runnerctl supervise`) reads the new image.
        self.sleep.hook = lambda _n: sv.write_private(self.paths.stop_flag, "drain\n")
        self.assertEqual(self.run_cli("supervise"), 0, self.last_err_text)
        self.assertIn("image %s" % NEW_IMAGE, self.log_text())

    def test_a_restart_that_outlasts_the_drain_limit_fails_clearly_and_replaces_nothing(self):
        self.installed(SLOTS=1)
        self.fg.set_queued(1)
        self.sup.tick()
        self.fg.set_queued(0)
        self.assertEqual(self.run_cli("restart"), 1)
        self.assertIn("restart --now", self.last_err_text)
        self.assertEqual(self.kickstarts(), [])
        self.assertEqual(self.fc.deleted_vms(), [])

    def test_restart_now_kills_the_vms_then_starts_a_fresh_supervisor(self):
        self.installed(SLOTS=1)
        self.fg.set_queued(1)
        self.sup.tick()
        self.assertEqual(self.run_cli("restart", "--now"), 0, self.last_err_text)
        self.assertEqual(self.fc.deleted_vms(), [self.fc.spawned[0].vm])
        self.assertEqual(self.kickstarts(), [["launchctl", "kickstart", "-k", SERVICE]])
        self.assertFalse(os.path.exists(self.paths.stop_flag))

    def test_restart_of_a_supervisor_that_is_not_running_just_starts_it(self):
        self.installed(SLOTS=1)
        self.fc.respond(("launchctl", "print"), sv.Result(113, "", "no such service"))
        self.assertEqual(self.run_cli("restart"), 0, self.last_err_text)
        self.assertEqual(len(self.kickstarts()), 1)
        self.assertFalse(os.path.exists(self.paths.stop_flag))


class TwoVmCapTests(fk.HarnessCase):
    def verify_clones(self):
        return [n for n in self.fc.cloned_vms() if n.startswith("nostromo-ci-verify-")]

    def test_selftest_clones_use_a_prefix_prune_never_deletes(self):
        self.write_config()
        self.assertEqual(self.run_cli("selftest"), 0, self.last_out_text + self.last_err_text)
        clones = self.fc.cloned_vms()
        self.assertEqual(len(clones), 1)
        self.assertTrue(clones[0].startswith("nostromo-ci-verify-MINI1-"), clones[0])
        self.assertFalse(clones[0].startswith(sv.RUN_PREFIX))

    def test_a_running_prune_does_not_delete_a_clone_mid_verify(self):
        self.write_config()
        seen = []

        def verify(_argv):
            clone = self.fc.cloned_vms()[0]
            self.run_cli("prune")
            seen.append(clone in self.fc.vms)
            return sv.Result(0, "OK\n")

        self.fc.respond(("tart", "exec"), verify)
        self.assertEqual(self.run_cli("image", "verify", fk.IMAGE), 0)
        self.assertEqual(seen, [True])

    def test_verify_refuses_while_a_pool_vm_is_live(self):
        self.write_config()
        self.touch(self.paths.state, '{"vms": ["nostromo-ci-run-MINI1-s1-aaaa1111"], "updated": 1}\n')
        for argv in (("selftest",), ("image", "verify", fk.IMAGE)):
            self.assertEqual(self.run_cli(*argv), 1)
            self.assertIn("runnerctl pause", self.last_err_text)
        self.assertEqual(self.fc.tart_calls("clone"), [])

    def test_a_draining_pool_still_counts_as_live(self):
        self.write_config()
        self.touch(self.paths.state, '{"vms": ["nostromo-ci-run-MINI1-s1-aaaa1111"], "updated": 1}\n')
        self.touch(self.paths.stop_flag, "drain\n")
        self.assertEqual(self.run_cli("selftest"), 1)
        self.assertEqual(self.fc.tart_calls("clone"), [])

    def test_verify_refuses_while_the_supervisor_runs_unpaused_and_proceeds_when_paused(self):
        self.write_config()
        self.fc.respond(("launchctl", "print"), RUNNING)
        self.assertEqual(self.run_cli("selftest"), 1)
        self.assertIn("runnerctl pause", self.last_err_text)
        self.assertEqual(self.fc.tart_calls("clone"), [])
        self.touch(self.paths.pause_flag, "paused\n")
        self.assertEqual(self.run_cli("selftest"), 0, self.last_out_text + self.last_err_text)

    def test_image_build_refuses_while_a_pool_vm_is_live(self):
        self.write_config()
        self.fc.vms.append("nostromo-ci-run-MINI1-s1-aaaa1111")
        self.fc.spawn(["tart", "run", "nostromo-ci-run-MINI1-s1-aaaa1111"], "/dev/null")
        code = self.run_cli("image", "build", "--base", "ghcr.io/x/y:latest", "--name", NEW_IMAGE)
        self.assertEqual(code, 1)
        self.assertEqual(self.fc.tart_calls("clone"), [])


if __name__ == "__main__":
    unittest.main()
