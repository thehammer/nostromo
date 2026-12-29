"""Helpers over the committed iOS project.pbxproj, shared by the watch-app tests. Not a test module."""

import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PBXPROJ_PATH = "iOS/Nostromo.xcodeproj/project.pbxproj"
COMMITTED_PBXPROJ = ROOT / PBXPROJ_PATH

# The entries of the Nostromo target's lists (as they appear there, with the trailing comma).
WATCH_EMBED_PHASE = "WA0000000000000000000014"
WATCH_DEPENDENCY = "WA0000000000000000000016"


def target_blocks(text):
    """{target name: the whole text of its PBXNativeTarget object}."""
    found = re.finditer(r"(?ms)^\t\t\w+ /\* ([^*]+?) \*/ = \{\n\t\t\tisa = PBXNativeTarget;.*?^\t\t\};\n", text)
    return {m.group(1): m.group(0) for m in found}


def list_ids(block, key):
    body = re.search(r"(?ms)^\t\t\t%s = \(\n(.*?)^\t\t\t\);" % key, block).group(1)
    return re.findall(r"(?m)^\t\t\t\t(\w+)", body)


def _replace_once(text, old, new):
    assert text.count(old) >= 1, "fixture out of date: %r is not in the project" % old
    return text.replace(old, new, 1)


def add_widgets_target(text):
    """The project plus a synthetic NostromoWatchWidgets extension embedded in the watch app."""
    objects = {
        "PBXContainerItemProxy": (
            "\t\tWW0000000000000000000001 /* PBXContainerItemProxy */ = {\n"
            "\t\t\tisa = PBXContainerItemProxy;\n"
            "\t\t\tcontainerPortal = AA000001000000000000004A /* Project object */;\n"
            "\t\t\tproxyType = 1;\n"
            "\t\t\tremoteGlobalIDString = WW0000000000000000000003;\n"
            "\t\t\tremoteInfo = NostromoWatchWidgets;\n"
            "\t\t};\n"),
        "PBXCopyFilesBuildPhase": (
            "\t\tWW0000000000000000000004 /* Embed Foundation Extensions */ = {\n"
            "\t\t\tisa = PBXCopyFilesBuildPhase;\n"
            "\t\t\tbuildActionMask = 2147483647;\n"
            "\t\t\tdstPath = \"\";\n"
            "\t\t\tdstSubfolderSpec = 13;\n"
            "\t\t\tfiles = (\n"
            "\t\t\t);\n"
            "\t\t\tname = \"Embed Foundation Extensions\";\n"
            "\t\t\trunOnlyForDeploymentPostprocessing = 0;\n"
            "\t\t};\n"),
        "PBXNativeTarget": (
            "\t\tWW0000000000000000000003 /* NostromoWatchWidgets */ = {\n"
            "\t\t\tisa = PBXNativeTarget;\n"
            "\t\t\tbuildPhases = (\n"
            "\t\t\t);\n"
            "\t\t\tdependencies = (\n"
            "\t\t\t);\n"
            "\t\t\tname = NostromoWatchWidgets;\n"
            "\t\t\tproductType = \"com.apple.product-type.app-extension\";\n"
            "\t\t};\n"),
        "PBXTargetDependency": (
            "\t\tWW0000000000000000000002 /* PBXTargetDependency */ = {\n"
            "\t\t\tisa = PBXTargetDependency;\n"
            "\t\t\ttarget = WW0000000000000000000003 /* NostromoWatchWidgets */;\n"
            "\t\t\ttargetProxy = WW0000000000000000000001 /* PBXContainerItemProxy */;\n"
            "\t\t};\n"),
    }
    for section, body in objects.items():
        marker = "/* End %s section */" % section
        text = _replace_once(text, marker, body + marker)
    watch = target_blocks(text)["NostromoWatch"]
    patched = _replace_once(watch, "\t\t\t);\n\t\t\tbuildRules",
                            "\t\t\t\tWW0000000000000000000004 /* Embed Foundation Extensions */,\n\t\t\t);\n\t\t\tbuildRules")
    patched = _replace_once(patched, "dependencies = (\n",
                            "dependencies = (\n\t\t\t\tWW0000000000000000000002 /* PBXTargetDependency */,\n")
    return _replace_once(text, watch, patched)
