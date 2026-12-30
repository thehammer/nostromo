#!/usr/bin/env python3
"""Make a copy of the iOS project that does not build or embed the watch app. Standard library only, no network.

  ios_without_watch.py stage <git repo> <dest>   extract the repo's HEAD into <dest> (which must not exist)
      and strip <dest>/iOS/Nostromo.xcodeproj; the repo itself is not touched
  ios_without_watch.py strip <project.pbxproj>   remove, from the Nostromo target only, the dependency on
      NostromoWatch and the build phase that embeds NostromoWatch.app (in place)

scripts/testflight.sh and CI use this while the watch app has no signing profiles (docs/testflight.md). The
watch targets stay in the project; nothing the Nostromo scheme builds refers to them any more.

Exit 0 on success; otherwise 1 with one line on stderr. A project without the expected entries is an error and
is left as it was: a build of some other shape must never pass for this one.
"""

import os
import re
import subprocess
import sys

APP_TARGET = "Nostromo"
WATCH_TARGET = "NostromoWatch"
PBXPROJ = os.path.join("iOS", "Nostromo.xcodeproj", "project.pbxproj")


class Unexpected(Exception):
    pass


def _objects(text, isa):
    """{id: body} of every multi-line object of that kind in a pbxproj."""
    found = re.findall(r"^\t\t(\w+) (?:/\*.*?\*/ )?= \{\n(.*?)^\t\t\};\n", text, re.M | re.S)
    return {oid: body for oid, body in found if re.search(r"^\t\t\tisa = %s;$" % isa, body, re.M)}


def _value(body, key):
    m = re.search(r"^\t\t\t%s = (\w+)" % key, body, re.M)
    return m.group(1) if m else None


def _list(body, key):
    """The object ids in `key = ( ... );`."""
    m = re.search(r"^\t\t\t%s = \(\n(.*?)^\t\t\t\);$" % key, body, re.M | re.S)
    return re.findall(r"^\t+(\w+)", m.group(1), re.M) if m else []


def _only(items, what):
    if len(items) != 1:
        raise Unexpected(f"expected exactly one {what}, found {len(items)}")
    return items[0]


def strip(text):
    """The project text without the Nostromo target's two references to the watch app."""
    targets = _objects(text, "PBXNativeTarget")

    def target(name):
        return _only([i for i, b in targets.items() if _value(b, "name") == name], f"target named {name}")

    app, watch = target(APP_TARGET), target(WATCH_TARGET)
    dependencies = _objects(text, "PBXTargetDependency")
    dependency = _only(
        [i for i in _list(targets[app], "dependencies") if _value(dependencies.get(i, ""), "target") == watch],
        f"dependency of {APP_TARGET} on {WATCH_TARGET}",
    )

    product = _value(targets[watch], "productReference")
    watch_files = {
        i for i, ref in re.findall(r"^\t\t(\w+) [^\n]*isa = PBXBuildFile; fileRef = (\w+)", text, re.M)
        if ref == product
    }
    phases = _objects(text, "PBXCopyFilesBuildPhase")
    embed = _only(
        [i for i in _list(targets[app], "buildPhases") if watch_files & set(_list(phases.get(i, ""), "files"))],
        f"build phase of {APP_TARGET} that embeds {WATCH_TARGET}.app",
    )
    if not set(_list(phases[embed], "files")) <= watch_files:
        raise Unexpected("the phase that embeds the watch app holds other files too; removing it would drop them")

    # Only the app target's own block changes: other targets may refer to the same objects.
    block = targets[app]
    for oid in (dependency, embed):
        block = re.sub(r"^\t\t\t\t%s\b[^\n]*\n" % oid, "", block, flags=re.M)
    return text.replace(targets[app], block, 1)


def strip_file(path):
    with open(path, encoding="utf-8") as fh:
        text = strip(fh.read())
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(text)


def stage(repo, dest):
    """HEAD's committed files in `dest`, with the project stripped. Relative paths in the project still resolve."""
    os.makedirs(dest)
    with subprocess.Popen(["git", "-C", repo, "archive", "--format=tar", "HEAD"], stdout=subprocess.PIPE) as git:
        tar = subprocess.run(["tar", "-x", "-C", dest], stdin=git.stdout)
    if git.returncode != 0 or tar.returncode != 0:
        raise Unexpected("cannot extract HEAD into the copy")
    strip_file(os.path.join(dest, PBXPROJ))


def main(argv):
    try:
        if len(argv) == 2 and argv[0] == "strip":
            strip_file(argv[1])
        elif len(argv) == 3 and argv[0] == "stage":
            stage(argv[1], argv[2])
        else:
            print(__doc__, file=sys.stderr)
            return 2
    except (OSError, UnicodeError, Unexpected) as e:
        print(f"ios_without_watch: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
