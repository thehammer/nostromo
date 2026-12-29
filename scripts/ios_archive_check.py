#!/usr/bin/env python3
"""Checks behind scripts/testflight.sh and the CI archive step. Standard library only, no network.

  ios_archive_check.py archive <X.xcarchive> [--tvos] [--no-watch] [--commit <full sha>] [--build N]
      The archive's app and extension agree on version, both carry PrivacyInfo.xcprivacy, both
      declare ITSAppUsesNonExemptEncryption = NO. With --commit the app's NostromoBuildCommit is
      that commit and NostromoBuildDirty is 0; with --build both targets carry that build number.
      With --tvos there is an app only (no extension) and no privacy manifest is asked for.
      With --no-watch the app holds no Watch directory (the watch app was left out of this build).
  ios_archive_check.py entitlements-file <path>   the committed entitlements file exists and carries aps-environment
  ios_archive_check.py entitlement          read an entitlements plist on stdin: aps-environment must be production
  ios_archive_check.py key-file <path> <key id>   the file exists, only its owner can read it (never reads it)
      and it keeps the name Apple gave it, AuthKey_<key id>.p8 (altool finds the key by that name)
  ios_archive_check.py export-options <in> <out> export <cert> <app profile> [<ext profile> [<watch profile> [<widgets profile>]]]
      copy ExportOptions.plist, destination and manual signing set
  ios_archive_check.py profile-installed <name> [--tvos <ExportOptions.plist>]   an installed, unexpired provisioning
      profile has that name; with --tvos it is also a tvOS profile for the app's bundle id under that plist's team
  ios_archive_check.py summary <X.xcarchive> [--tvos]   print `key=value` lines: version, build, commit (not for tvOS)
  ios_archive_check.py disk-free <path> <min GB>   at least that much space is free where <path> would be written
  ios_archive_check.py record <file> <commit> <build> <version> [ios|tvos]   write that platform's entry in the
      last-upload record (atomically, 0600), keeping the other's
  ios_archive_check.py record-read <file> [ios|tvos]   print that entry as `key=value` lines; exit 1 when there is none

Exit 0 when everything holds; otherwise 1 with one line per problem on stderr. None of these
reads, prints or logs a key: `key-file` looks at the file's mode and name only, and its messages never
carry the path or the key id. The record holds the commit, build number, marketing version and UTC time,
never a credential or a path.
"""

import datetime
import json
import os
import plistlib
import shutil
import stat
import sys
import tempfile

APP_ID = "com.hammer.nostromo.ios"
NSE_ID = "com.hammer.nostromo.ios.NotificationService"
WATCH_ID = "com.hammer.nostromo.ios.watchkitapp"
WIDGETS_ID = "com.hammer.nostromo.ios.watchkitapp.widgets"
PROFILE_DIRS = (
    "~/Library/Developer/Xcode/UserData/Provisioning Profiles",
    "~/Library/MobileDevice/Provisioning Profiles",
)
APP = "Products/Applications"
MANIFEST = "PrivacyInfo.xcprivacy"


def _plist(path):
    with open(path, "rb") as fh:
        return plistlib.load(fh)


def _profile_installed(name, tvos_app_id=None):
    """True when an installed .mobileprovision has this Name and has not expired (and, given tvos_app_id, is a
    tvOS profile for that application identifier). Prints nothing from the profile."""
    import subprocess
    now = datetime.datetime.now(datetime.timezone.utc)
    for d in PROFILE_DIRS:
        d = os.path.expanduser(d)
        if not os.path.isdir(d):
            continue
        for f in sorted(os.listdir(d)):
            if not f.endswith(".mobileprovision"):
                continue
            r = subprocess.run(["security", "cms", "-D", "-i", os.path.join(d, f)], capture_output=True)
            if r.returncode != 0:
                continue
            try:
                info = plistlib.loads(r.stdout)
            except Exception:
                continue
            exp = info.get("ExpirationDate")
            if exp is not None and exp.tzinfo is None:
                exp = exp.replace(tzinfo=datetime.timezone.utc)
            if info.get("Name") != name or (exp is not None and exp <= now):
                continue
            if tvos_app_id is None or (
                "tvOS" in info.get("Platform", [])
                and info.get("Entitlements", {}).get("application-identifier") == tvos_app_id
            ):
                return True
    return False


def _bundles(archive, tvos=False):
    apps_dir = os.path.join(archive, *APP.split("/"))
    apps = sorted(n for n in os.listdir(apps_dir) if n.endswith(".app")) if os.path.isdir(apps_dir) else []
    if len(apps) != 1:
        return None, None, [f"expected exactly one .app under {APP}, found {len(apps)}"]
    app = os.path.join(apps_dir, apps[0])
    plugins = os.path.join(app, "PlugIns")
    appexes = sorted(n for n in os.listdir(plugins) if n.endswith(".appex")) if os.path.isdir(plugins) else []
    if tvos:
        return app, None, [f"the TV app has no extension, found {len(appexes)} in PlugIns"] if appexes else []
    if len(appexes) != 1:
        return app, None, [f"expected exactly one .appex in PlugIns, found {len(appexes)}"]
    return app, os.path.join(plugins, appexes[0]), []


def check_archive(archive, commit=None, build=None, tvos=False, no_watch=False):
    app, ext, problems = _bundles(archive, tvos)
    if problems:
        return problems
    if no_watch and os.path.lexists(os.path.join(app, "Watch")):
        problems.append("the watch app was to be left out, but the app holds a Watch directory")
    infos = {}
    bundles = [("app", app)] if tvos else [("app", app), ("extension", ext)]
    for label, bundle in bundles:
        if not tvos and not os.path.isfile(os.path.join(bundle, MANIFEST)):
            problems.append(f"the {label} has no {MANIFEST} inside the archive")
        info_path = os.path.join(bundle, "Info.plist")
        if not os.path.isfile(info_path):
            problems.append(f"the {label} has no Info.plist")
            continue
        infos[label] = _plist(info_path)
        if infos[label].get("ITSAppUsesNonExemptEncryption") is not False:
            problems.append(f"the {label} does not declare ITSAppUsesNonExemptEncryption = NO")
    if len(infos) != len(bundles):
        return problems
    a = infos["app"]
    if not tvos:
        e = infos["extension"]
        if a.get("CFBundleShortVersionString") != e.get("CFBundleShortVersionString"):
            problems.append(
                "version mismatch: app %r, extension %r (App Store validation rejects this)"
                % (a.get("CFBundleShortVersionString"), e.get("CFBundleShortVersionString"))
            )
        if a.get("CFBundleVersion") != e.get("CFBundleVersion"):
            problems.append(
                "build number mismatch: app %r, extension %r" % (a.get("CFBundleVersion"), e.get("CFBundleVersion"))
            )
    if build is not None:
        for label, info in infos.items():
            if info.get("CFBundleVersion") != str(build):
                problems.append(f"the {label} has build number {info.get('CFBundleVersion')!r}, expected {build}")
    if commit is not None:
        got = str(a.get("NostromoBuildCommit", ""))
        if got in ("", "unknown") or not commit.startswith(got):
            problems.append(f"NostromoBuildCommit is {got!r}, not HEAD")
        if str(a.get("NostromoBuildDirty", "")) != "0":
            problems.append(f"NostromoBuildDirty is {a.get('NostromoBuildDirty')!r}, not 0")
    return problems


APP_GROUP = "group.com.hammer.nostromo.ios"


def check_entitlement(data, push=True):
    """The exported bundle's entitlements: production push (the app only) and the shared app group (both)."""
    try:
        ent = plistlib.loads(data)
    except Exception:
        return ["the entitlements are not a readable plist"]
    problems = []
    if push:
        got = ent.get("aps-environment")
        if got != "production":
            problems.append(f"aps-environment is {got!r}, not 'production'")
    if APP_GROUP not in (ent.get("com.apple.security.application-groups") or []):
        problems.append(f"the app group {APP_GROUP} is missing from the entitlements")
    return problems


def check_entitlements_file(path):
    try:
        ent = _plist(path)
    except (OSError, plistlib.InvalidFileException, ValueError):
        return [f"{path} is missing or not a plist"]
    return [] if "aps-environment" in ent else [f"{path} has no aps-environment"]


def check_key_file(path, key_id):
    if os.path.basename(path) != f"AuthKey_{key_id}.p8":
        return ["the key file is not named AuthKey_<key id>.p8: rename the key file to the name Apple gave it"]
    try:
        st = os.stat(path)
    except OSError:
        return ["ASC_KEY_PATH does not point at a readable file"]
    if not stat.S_ISREG(st.st_mode):
        return ["ASC_KEY_PATH is not a regular file"]
    if st.st_mode & 0o077:
        return ["the key file is readable by group or others: chmod 600 it"]
    return []


def check_disk_free(path, min_gb):
    probe = os.path.abspath(path)
    while not os.path.exists(probe) and os.path.dirname(probe) != probe:
        probe = os.path.dirname(probe)
    free_gb = shutil.disk_usage(probe).free / 1e9
    if free_gb < min_gb:
        return [f"only {free_gb:.1f} GB free, below the {min_gb:g} GB floor (an archive needs several GB)"]
    return []


def _make_private_dir(path):
    missing = []
    while not os.path.isdir(path):
        missing.append(path)
        path = os.path.dirname(path)
    for d in reversed(missing):
        os.mkdir(d, 0o700)


def _load_records(path):
    """The record as {platform: entry}. A file written before there were platforms is one iOS entry."""
    try:
        with open(path) as fh:
            data = json.load(fh)
    except (OSError, ValueError):
        return {}
    if not isinstance(data, dict):
        return {}
    return {"ios": data} if "commit" in data else data


def write_record(path, commit, build, version, platform="ios"):
    directory = os.path.dirname(path)
    _make_private_dir(directory)
    records = _load_records(path)
    records[platform] = {
        "commit": commit,
        "build": build,
        "version": version,
        "time": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    }
    fd, tmp = tempfile.mkstemp(prefix=".last-upload.", dir=directory)  # mkstemp creates it 0600
    try:
        with os.fdopen(fd, "w") as fh:
            json.dump(records, fh)
            fh.write("\n")
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp, path)
    except BaseException:
        if os.path.exists(tmp):
            os.unlink(tmp)
        raise


def read_record(path, platform="ios"):
    try:
        record = _load_records(path)[platform]
        return [f"{k}={record[k]}" for k in ("commit", "build", "version", "time")], []
    except (KeyError, TypeError):
        return [], ["there is no readable upload record"]


def main(argv):
    if not argv:
        print(__doc__, file=sys.stderr)
        return 2
    cmd, rest = argv[0], argv[1:]
    problems = []
    if cmd == "archive":
        opts = {"--commit": None, "--build": None}
        path = None
        it = iter(rest)
        tvos = no_watch = False
        for a in it:
            if a == "--tvos":
                tvos = True
            elif a == "--no-watch":
                no_watch = True
            elif a in opts:
                opts[a] = next(it, None)
            else:
                path = a
        if not path:
            print("usage: archive <X.xcarchive> [--commit SHA] [--build N]", file=sys.stderr)
            return 2
        problems = check_archive(path, opts["--commit"], opts["--build"], tvos, no_watch)
    elif cmd == "entitlement":
        problems = check_entitlement(sys.stdin.buffer.read(), push="--no-push" not in rest)
    elif cmd == "entitlements-file" and len(rest) == 1:
        problems = check_entitlements_file(rest[0])
    elif cmd == "key-file" and len(rest) == 2:
        problems = check_key_file(rest[0], rest[1])
    elif cmd == "disk-free" and len(rest) == 2:
        problems = check_disk_free(rest[0], float(rest[1]))
    elif cmd == "record" and len(rest) in (4, 5):
        write_record(*rest)
    elif cmd == "record-read" and len(rest) in (1, 2):
        lines, problems = read_record(*rest)
        if lines:
            print("\n".join(lines))
    elif cmd == "export-options" and 5 <= len(rest) <= 8 and rest[2] == "export":
        opts = _plist(rest[0])
        opts["destination"] = rest[2]
        opts["signingStyle"] = "manual"
        opts["signingCertificate"] = rest[3]
        opts["provisioningProfiles"] = dict(zip((APP_ID, NSE_ID, WATCH_ID, WIDGETS_ID), rest[4:]))
        with open(rest[1], "wb") as fh:
            plistlib.dump(opts, fh)
    elif cmd == "profile-installed" and (len(rest) == 1 or len(rest) == 3 and rest[1] == "--tvos"):
        tvos_app_id = f"{_plist(rest[2])['teamID']}.{APP_ID}" if len(rest) == 3 else None
        if not _profile_installed(rest[0], tvos_app_id):
            problems.append("no installed, unexpired provisioning profile with that name")
    elif cmd == "summary" and (len(rest) == 1 or rest[1:] == ["--tvos"]):
        tvos = len(rest) == 2
        app, _, problems = _bundles(rest[0], tvos)
        if not problems:
            info = _plist(os.path.join(app, "Info.plist"))
            print("version=%s" % info.get("CFBundleShortVersionString", "unknown"))
            print("build=%s" % info.get("CFBundleVersion", "unknown"))
            if not tvos:
                print("commit=%s" % info.get("NostromoBuildCommit", "unknown"))
    else:
        print(__doc__, file=sys.stderr)
        return 2
    for p in problems:
        print("ios_archive_check: " + p, file=sys.stderr)
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
