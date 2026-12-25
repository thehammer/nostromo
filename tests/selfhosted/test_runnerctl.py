"""`runnerctl` operator commands of the self-hosted macOS pool: init, use-image, doctor, image
verify, install-agent, start/pause/resume, log rotation.

Run with:
    python3 -I -m unittest discover -s tests/selfhosted -v
"""

import os
import plistlib
import unittest

import selfhosted_fakes as fk
from selfhosted_fakes import sv

NEW_IMAGE = "nostromo-ci-xcode-26.5-20260301"
PLIST_NAME = "dev.nostromo.ci-runner-supervisor.plist"


class InitTests(fk.HarnessCase):
    def init(self, repo=fk.REPO, host=fk.HOST, image=fk.IMAGE, *extra):
        return self.run_cli("init", "--repo", repo, "--host-id", host, "--image", image, *extra)

    def test_init_writes_a_private_config_under_the_home_config_directory(self):
        self.assertEqual(self.init(), 0, self.last_err_text)
        path = os.path.join(self.home, ".config", "nostromo-ci-runner", "config.env")
        self.assertTrue(os.path.isfile(path))
        self.assertEqual(self.mode(path), 0o600)
        with open(path, "r", encoding="utf-8") as f:
            values = sv.parse_env_text(f.read())
        self.assertEqual((values["REPO"], values["HOST_ID"], values["IMAGE"]), (fk.REPO, fk.HOST, fk.IMAGE))

    def test_init_accepts_one_and_two_slots(self):
        for slots in ("1", "2"):
            with self.subTest(slots=slots):
                self.build_world()
                self.assertEqual(self.init(fk.REPO, fk.HOST, fk.IMAGE, "--slots", slots), 0)
                self.assertEqual(sv.load_config(self.paths.config).slots, int(slots))

    def test_init_rejects_an_invalid_host_id_repo_or_image_and_writes_nothing(self):
        bad = [
            ("host id lowercase", dict(host="mini1")),
            ("host id with a space", dict(host="MINI 1")),
            ("host id with a dash", dict(host="MINI-1")),
            ("host id empty", dict(host="")),
            ("host id too long", dict(host="A" * 33)),
            ("repo without a slash", dict(repo="widgets")),
            ("repo with a space", dict(repo="acme/wid gets")),
            ("repo with extra path", dict(repo="acme/widgets/extra")),
            ("repo empty", dict(repo="")),
            ("image without the prefix", dict(image="macos-tahoe-base")),
            ("image with another nostromo prefix", dict(image="nostromo-other-26.4")),
            ("image that is only the prefix", dict(image="nostromo-ci-xcode-")),
            ("image with a shell metacharacter", dict(image="nostromo-ci-xcode-1;rm")),
        ]
        for name, kwargs in bad:
            with self.subTest(case=name):
                self.build_world()
                self.assertEqual(self.init(**kwargs), 1)
                self.assertFalse(os.path.exists(self.paths.config))

    def test_config_validation_rejects_the_same_values_when_read_from_a_file(self):
        for key, value in (("HOST_ID", "mini1"), ("REPO", "nope"), ("IMAGE", "my-vm"), ("NET", "bridged"),
                           ("MIN_FREE_GB", "lots"), ("BOGUS_KEY", "1")):
            with self.subTest(key=key):
                with self.assertRaises(sv.ConfigError):
                    sv.Config(self.config_values(**{key: value}))


class UseImageTests(fk.HarnessCase):
    def setUp(self):
        super().setUp()
        self.write_config(SLOTS=1, VM_CPU=3)
        os.chmod(self.paths.config, 0o600)
        self.fc.vms += [NEW_IMAGE, "macos-tahoe-base"]

    def test_use_image_switches_to_an_image_that_exists_and_keeps_the_file_private(self):
        self.assertEqual(self.run_cli("use-image", NEW_IMAGE), 0, self.last_err_text)
        config = sv.load_config(self.paths.config)
        self.assertEqual(config.image, NEW_IMAGE)
        self.assertEqual((config.slots, config.vm_cpu, config.repo), (1, 3, fk.REPO))
        self.assertEqual(self.mode(self.paths.config), 0o600)

    def test_use_image_refuses_an_image_tart_does_not_have_and_leaves_the_config_alone(self):
        before = self.read_config()
        self.assertEqual(self.run_cli("use-image", "nostromo-ci-xcode-26.9-20260901"), 1)
        self.assertEqual(self.read_config(), before)

    def test_use_image_refuses_an_existing_vm_without_the_image_prefix(self):
        before = self.read_config()
        self.assertEqual(self.run_cli("use-image", "macos-tahoe-base"), 1)
        self.assertEqual(self.read_config(), before)


class DoctorTests(fk.HarnessCase):
    def test_a_healthy_host_passes_every_check(self):
        self.write_config()
        self.assertEqual(self.run_cli("doctor"), 0, self.last_out_text)
        self.assertFalse([l for l in self.last_out_text.splitlines() if l.startswith("FAIL")])

    def test_doctor_fails_and_says_what_is_wrong(self):
        def no_tart(t):
            t.fc.respond(("tart", "--version"), sv.Result(127, "", "tart: not found"))

        def no_image(t):
            t.fc.vms.remove(fk.IMAGE)

        def no_token(t):
            t.fc.token = None

        def low_disk(t):
            t.free_gb = 5.0

        def no_softnet(t):
            t.fc.available.discard("softnet")

        def old_tart(t):
            t.fc.respond(("tart", "run", "--help"), sv.Result(0, "OPTIONS:\n  --no-graphics\n"))

        for name, break_it in (("tart missing", no_tart), ("image missing", no_image),
                               ("no keychain token", no_token), ("low disk", low_disk),
                               ("softnet missing", no_softnet), ("tart too old", old_tart)):
            with self.subTest(problem=name):
                self.build_world()
                self.write_config()
                break_it(self)
                self.assertEqual(self.run_cli("doctor"), 1, self.last_out_text)
                self.assertTrue(any(l.startswith("FAIL") for l in self.last_out_text.splitlines()))

    def test_doctor_without_a_config_fails_and_points_at_init(self):
        self.assertEqual(self.run_cli("doctor"), 1)
        self.assertIn("init", self.last_out_text)

    def test_doctor_never_touches_the_hosts_vms(self):
        self.write_config()
        self.run_cli("doctor")
        self.assertEqual(self.fc.deleted_vms(), [])
        self.assertEqual(self.fc.tart_calls("clone"), [])


class ImageVerifyTests(fk.HarnessCase):
    def test_a_good_image_verifies_and_the_throwaway_clone_is_deleted(self):
        self.write_config()
        self.assertEqual(self.run_cli("image", "verify", fk.IMAGE), 0, self.last_out_text)
        self.assertEqual(self.fc.run_vms(), [])
        self.assertEqual(len(self.fc.spawned), 1)
        for flag in ("--no-graphics", "--no-clipboard"):
            self.assertIn(flag, self.fc.spawned[0].argv)

    def test_a_bad_image_fails_verification_and_the_clone_is_still_deleted(self):
        self.write_config()
        self.fc.exec_result = sv.Result(1, "MISSING xcode\n", "")
        self.assertEqual(self.run_cli("image", "verify", fk.IMAGE), 1)
        self.assertEqual(self.fc.run_vms(), [])

    def test_verifying_an_image_that_does_not_exist_fails_without_cloning(self):
        self.write_config()
        self.assertEqual(self.run_cli("image", "verify", "nostromo-ci-xcode-nope-20260101"), 1)
        self.assertEqual(self.fc.tart_calls("clone"), [])


class AgentTests(fk.HarnessCase):
    def install(self):
        self.write_config()
        self.assertEqual(self.run_cli("install-agent"), 0, self.last_err_text)
        path = os.path.join(self.home, "Library", "LaunchAgents", PLIST_NAME)
        self.assertTrue(os.path.isfile(path), "no LaunchAgent plist at %s" % path)
        with open(path, "rb") as f:
            return path, plistlib.load(f)

    def test_install_agent_renders_a_launch_agent_that_supervises_at_login(self):
        _path, plist = self.install()
        self.assertEqual(plist["Label"], "dev.nostromo.ci-runner-supervisor")
        self.assertIs(plist["RunAtLoad"], True)
        self.assertEqual(plist["KeepAlive"], {"SuccessfulExit": False})
        self.assertEqual(plist["Nice"], 5)
        args = plist["ProgramArguments"]
        self.assertEqual(len(args), 3)
        self.assertEqual(args[0], "/usr/bin/python3")
        self.assertTrue(args[1].endswith("/scripts/selfhosted/runnerctl"), args[1])
        self.assertTrue(os.path.isfile(args[1]), "the plist points at a runnerctl that does not exist")
        self.assertEqual(args[2], "supervise")

    def test_the_agent_logs_under_the_homes_library_logs(self):
        _path, plist = self.install()
        logs = os.path.join(self.home, "Library", "Logs", "nostromo-ci-runner")
        for key in ("StandardOutPath", "StandardErrorPath"):
            self.assertTrue(plist[key].startswith(logs + os.sep), plist[key])

    def test_the_rendered_plist_has_no_unfilled_placeholders(self):
        path, _plist = self.install()
        with open(path, "r", encoding="utf-8") as f:
            self.assertNotIn("{{", f.read())

    def test_a_home_with_xml_special_characters_still_renders_a_valid_plist(self):
        self.home = os.path.join(self.sandbox, "a&b <c>")
        os.makedirs(self.home)
        self.paths = sv.Paths(self.home, self.tmpdir)
        _path, plist = self.install()
        self.assertTrue(plist["StandardOutPath"].startswith(self.home + os.sep))

    def test_install_agent_needs_a_config_first(self):
        self.assertEqual(self.run_cli("install-agent"), 1)
        self.assertFalse(os.path.exists(self.paths.agent_plist))

    def test_uninstall_agent_removes_the_plist_and_asks_launchd_to_unload_it(self):
        path, _plist = self.install()
        self.assertEqual(self.run_cli("uninstall-agent"), 0)
        self.assertFalse(os.path.exists(path))
        self.assertTrue(any(a[:2] == ["launchctl", "bootout"] for a in self.fc.calls))

    def test_start_needs_an_installed_agent(self):
        self.write_config()
        self.assertEqual(self.run_cli("start"), 1)
        self.assertEqual([a for a in self.fc.calls if a[0] == "launchctl"], [])

    def test_start_clears_a_stop_flag_and_asks_launchd_to_run_the_agent(self):
        self.install()
        self.touch(self.paths.stop_flag, "drain\n")
        self.assertEqual(self.run_cli("start"), 0, self.last_err_text)
        self.assertFalse(os.path.exists(self.paths.stop_flag))
        self.assertTrue(any(a[0] == "launchctl" and "gui/501" in " ".join(a) for a in self.fc.calls))

    def test_status_reports_without_changing_anything(self):
        self.write_config()
        self.assertEqual(self.run_cli("status"), 0, self.last_err_text)
        self.assertTrue(self.last_out_text.strip())
        self.assertEqual(self.fc.deleted_vms(), [])
        self.assertEqual(self.fg.heartbeat_writes(), [])


class LogRotationTests(fk.HarnessCase):
    def test_writing_past_max_bytes_rotates_the_log_to_dot_one(self):
        log = sv.Log(self.paths.log, clock=self.clock, max_bytes=300)
        for n in range(1, 31):
            log("line number %02d " % n + "x" * 20)
        self.assertTrue(os.path.exists(self.paths.log + ".1"))
        self.assertLessEqual(os.path.getsize(self.paths.log), 300)
        self.assertFalse(os.path.exists(self.paths.log + ".2"), "only one rotated generation is kept")
        with open(self.paths.log, "r", encoding="utf-8") as f:
            self.assertIn("line number 30", f.read())

    def test_rotation_keeps_the_lines_written_just_before_it(self):
        log = sv.Log(self.paths.log, clock=self.clock, max_bytes=200)
        for n in range(1, 8):
            log("entry %d " % n + "y" * 40)
        with open(self.paths.log + ".1", "r", encoding="utf-8") as f:
            rotated = f.read()
        with open(self.paths.log, "r", encoding="utf-8") as f:
            current = f.read()
        self.assertIn("entry 7", rotated + current)
        self.assertTrue(rotated.strip(), "the rotated file should hold the older lines")

    def test_a_log_below_max_bytes_is_not_rotated(self):
        log = sv.Log(self.paths.log, clock=self.clock, max_bytes=10000)
        for n in range(5):
            log("small %d" % n)
        self.assertFalse(os.path.exists(self.paths.log + ".1"))


if __name__ == "__main__":
    unittest.main()
