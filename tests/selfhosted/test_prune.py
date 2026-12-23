"""Pruning of orphan VMs, old images, Tart caches and leftover runner registrations.

The pool shares a Mac with the operator's own VMs: prune may only ever remove `nostromo-ci-run-*`
orphans, `nostromo-ci-xcode-*` images beyond IMAGE and the newest previous one, and this host's
own idle runner registrations.

Run with:
    python3 -I -m unittest discover -s tests/selfhosted -v
"""

import os
import unittest

import selfhosted_fakes as fk
from selfhosted_fakes import sv

IMAGE = "nostromo-ci-xcode-26.4.1-20260101"
PREVIOUS = "nostromo-ci-xcode-26.4-20251201"
OLD = ["nostromo-ci-xcode-26.3-20251001", "nostromo-ci-xcode-26.2-20250801"]
NOT_OURS = ["macos-tahoe-base", "my-vm", "nostromo-other", "nostromo-ci-scratch", "tart-base-20250101",
            "nostromo-ci-verify-MINI1-abcd1234"]
CACHES = ["tart", "prune", "--entries=caches", "--older-than=7"]


class PruneTests(fk.HarnessCase):
    def prune(self, live=()):
        self.make_supervisor()
        self.fc.calls[:] = []
        return sv.prune(sv.Tart(self.fc), self.config, set(live), lambda _m: None)

    def test_only_orphan_run_vms_and_old_images_are_deleted(self):
        orphan = "nostromo-ci-run-MINI1-s1-aaaa1111"
        live = "nostromo-ci-run-MINI1-s2-bbbb2222"
        self.fc.vms += [PREVIOUS] + OLD + NOT_OURS + [orphan, live]
        self.prune(live=[live])
        self.assertEqual(sorted(self.fc.deleted_vms()), sorted([orphan] + OLD))

    def test_the_configured_image_and_the_newest_previous_one_are_never_deleted(self):
        self.fc.vms += [PREVIOUS] + OLD
        self.prune()
        self.assertIn(IMAGE, self.fc.vms)
        self.assertIn(PREVIOUS, self.fc.vms)
        self.assertNotIn(IMAGE, self.fc.deleted_vms())
        self.assertNotIn(PREVIOUS, self.fc.deleted_vms())

    def test_newest_previous_means_the_newest_date_not_the_highest_version(self):
        newer_date_lower_name = "nostromo-ci-xcode-26.10-20251201"
        older_date_higher_name = "nostromo-ci-xcode-26.4.1-20251101"
        self.fc.vms += [newer_date_lower_name, older_date_higher_name]
        self.prune()
        self.assertEqual(self.fc.deleted_vms(), [older_date_higher_name])

    def test_a_previous_image_newer_than_the_configured_one_is_kept_as_the_previous_one(self):
        newer = "nostromo-ci-xcode-26.5-20260301"
        self.fc.vms += [newer, PREVIOUS]
        self.prune()
        self.assertEqual(self.fc.deleted_vms(), [PREVIOUS])
        self.assertIn(newer, self.fc.vms)

    def test_nothing_without_the_nostromo_ci_prefix_is_ever_deleted(self):
        self.fc.vms += NOT_OURS + OLD + [PREVIOUS]
        self.prune()
        for name in NOT_OURS:
            self.assertNotIn(name, self.fc.deleted_vms())
            self.assertIn(name, self.fc.vms)

    def test_with_only_the_configured_image_nothing_is_deleted_but_caches_are_pruned(self):
        self.prune()
        self.assertEqual(self.fc.deleted_vms(), [])
        self.assertIn(CACHES, self.fc.calls)

    def test_old_tart_caches_are_pruned_after_a_week(self):
        self.fc.vms += OLD
        self.prune()
        self.assertIn(CACHES, self.fc.calls)

    def test_a_live_run_vm_is_never_deleted(self):
        live = ["nostromo-ci-run-MINI1-s1-aaaa1111", "nostromo-ci-run-MINI1-s2-bbbb2222"]
        self.fc.vms += live
        self.prune(live=live)
        self.assertEqual(self.fc.deleted_vms(), [])

    def test_runnerctl_prune_deletes_orphans_but_keeps_the_vms_the_supervisor_reports_live(self):
        orphan = "nostromo-ci-run-MINI1-s1-aaaa1111"
        live = "nostromo-ci-run-MINI1-s2-bbbb2222"
        self.write_config()
        self.fc.vms += [orphan, live] + NOT_OURS
        self.touch(self.paths.state, '{"vms": ["%s"], "updated": 1}\n' % live)
        self.assertEqual(self.run_cli("prune"), 0, self.last_err_text)
        self.assertEqual(self.fc.deleted_vms(), [orphan])

    def test_the_supervisor_prunes_orphans_on_its_first_tick_and_hourly_but_spares_live_vms(self):
        orphan = "nostromo-ci-run-MINI1-s9-orphan000"
        self.make_supervisor(SLOTS=1, MAX_JOB_MINUTES=1440)
        self.fc.vms.append(orphan)
        self.fg.set_queued(1)
        self.sup.tick()
        self.assertIn(orphan, self.fc.deleted_vms())
        live = self.fc.spawned[0].vm
        rid = list(self.fg.runners)[0]
        self.fg.set_runner(rid, status="online", busy=True)
        self.fg.set_queued(0)
        self.clock.advance(15)
        self.sup.tick()
        orphan2 = "nostromo-ci-run-MINI1-s8-orphan111"
        self.fc.vms.append(orphan2)
        self.clock.advance(3700)
        self.sup.tick()
        self.assertIn(orphan2, self.fc.deleted_vms())
        self.assertNotIn(live, self.fc.deleted_vms())
        self.assertNotIn(rid, self.fg.deleted_runner_ids())
        self.assertIsNone(self.fc.spawned[0].poll())


class PruneLiveVmTests(fk.HarnessCase):
    ORPHAN = "nostromo-ci-run-MINI1-s1-aaaa1111"
    LIVE = "nostromo-ci-run-MINI1-s2-bbbb2222"

    def test_runnerctl_prune_keeps_vms_in_the_state_file_while_a_stop_drains(self):
        self.write_config()
        self.fc.vms += [self.ORPHAN, self.LIVE]
        self.touch(self.paths.state, '{"vms": ["%s"], "updated": 1}\n' % self.LIVE)
        self.touch(self.paths.stop_flag, "drain\n")
        self.assertEqual(self.run_cli("prune"), 0, self.last_err_text)
        self.assertEqual(self.fc.deleted_vms(), [self.ORPHAN])

    def test_runnerctl_prune_keeps_a_run_vm_whose_process_is_running_even_if_unrecorded(self):
        self.write_config()
        self.fc.vms.append(self.LIVE)
        self.fc.spawn(["tart", "run", self.LIVE], "/dev/null")
        self.assertEqual(self.run_cli("prune"), 0, self.last_err_text)
        self.assertEqual(self.fc.deleted_vms(), [])

    def test_runnerctl_prune_stops_when_it_cannot_tell_what_runs(self):
        self.write_config()
        self.fc.vms.append(self.ORPHAN)
        self.fc.respond(("tart", "list", "--source", "local", "--format"), sv.Result(1, "", "boom"))
        self.assertEqual(self.run_cli("prune"), 1)
        self.assertEqual(self.fc.deleted_vms(), [])

    def test_a_vm_is_recorded_in_the_state_file_before_it_is_cloned(self):
        self.make_supervisor(SLOTS=1)
        seen = []

        def clone(argv):
            with open(self.paths.state, "r", encoding="utf-8") as f:
                seen.append(argv[3] in f.read())
            self.fc.vms.append(argv[3])
            return sv.Result(0)

        self.fc.respond(("tart", "clone"), clone)
        self.fg.set_queued(1)
        self.sup.tick()
        self.assertEqual(seen, [True])


class OrphanJitFolderTests(fk.HarnessCase):
    def make_orphan_folder(self, name):
        path = self.jit_dir(name)
        os.makedirs(path, mode=0o700)
        self.touch(os.path.join(path, "jit"), "secret")
        return path

    def test_the_supervisors_prune_removes_folders_of_vms_that_no_longer_exist_and_keeps_live_ones(self):
        self.make_supervisor(SLOTS=1)
        gone = self.make_orphan_folder("nostromo-ci-run-MINI1-s1-dead0000")
        deleted_vm = "nostromo-ci-run-MINI1-s1-orph0000"
        self.fc.vms.append(deleted_vm)
        orphan_with_vm = self.make_orphan_folder(deleted_vm)
        other = os.path.join(self.paths.jit_root, "prov-keepme")
        os.makedirs(other, mode=0o700)
        self.fg.set_queued(1)
        self.sup.tick()
        live = self.fc.spawned[0].vm
        self.assertFalse(os.path.exists(gone))
        self.assertFalse(os.path.exists(orphan_with_vm))
        self.assertTrue(os.path.isdir(self.jit_dir(live)))
        self.assertTrue(os.path.isdir(other), "only nostromo-ci-run-* folders are pruned")

    def test_runnerctl_prune_removes_orphan_folders(self):
        self.write_config()
        gone = self.make_orphan_folder("nostromo-ci-run-MINI1-s1-dead0000")
        live = self.make_orphan_folder("nostromo-ci-run-MINI1-s2-live0000")
        self.touch(self.paths.state, '{"vms": ["nostromo-ci-run-MINI1-s2-live0000"], "updated": 1}\n')
        self.assertEqual(self.run_cli("prune"), 0, self.last_err_text)
        self.assertFalse(os.path.exists(gone))
        self.assertTrue(os.path.isdir(live))


class PruneRegistrationTests(fk.HarnessCase):
    def test_only_idle_unlisted_registrations_of_this_host_are_deleted(self):
        self.make_supervisor()
        idle_offline = self.fg.add_runner("MINI1-s1-aaaa1111", "offline")
        idle_second = self.fg.add_runner("MINI1-s2-bbbb2222", "offline")
        busy = self.fg.add_runner("MINI1-s1-cccc3333", "online", busy=True)
        live = self.fg.add_runner("MINI1-s2-dddd4444", "offline")
        other_host = self.fg.add_runner("MINI2-s1-eeee5555", "offline")
        longer_host = self.fg.add_runner("MINI10-s1-ffff6666", "offline")
        manual = self.fg.add_runner("mac-mini-manual", "offline")
        deleted = sv.prune_registrations(sv.GitHub(fk.REPO, fk.TOKEN, transport=self.fg), self.config,
                                         {live}, lambda _m: None)
        self.assertEqual(sorted(self.fg.deleted_runner_ids()), sorted([idle_offline, idle_second]))
        self.assertEqual(sorted(deleted), sorted([idle_offline, idle_second]))
        for rid in (busy, live, other_host, longer_host, manual):
            self.assertIn(rid, self.fg.runners)


if __name__ == "__main__":
    unittest.main()
