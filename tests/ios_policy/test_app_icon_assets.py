"""App icon assets: both apps' icons came from the one SVG, and nothing shadows them.

Pure standard library; reads PNG headers and bytes, never renders (the runners have no
rsvg-convert, ictool or actool). `macOS/icon/build-icon.sh` writes `macOS/icon/icon-manifest.json`
with the sha256 of `nostromo-icon.svg` and of every generated file (both `AppIcon.icon` packages,
the glyph, the review sheet), and the tool versions and design generation it ran with; the recorded
hashes are what prove both apps came from the same SVG by the same script. Editing the SVG
without re-running the script, or hand-editing a generated file, fails here. The packages' own
shape, their agreement with the generator and their project wiring are in test_glass_icon_package.py.

What changed: the apps used to ship classic `AppIcon.appiconset` PNG catalogs and the glass package
was an experiment. The package now ships as `AppIcon.icon` in each app, so the PNG-catalog checks
(slot lists, sizes, opaque light master) were retired with the catalogs, and the small-sizes
preview with them.
  * Silent shadowing: `actool` prefers an `.icon` over a same-named `AppIcon.appiconset` and never
    warns, so a classic set that came back would look fine in review and never render.
    `check_no_classic_set` keeps both catalogs free of one.
  * The two copies: each Xcode project builds from its own app directory, so the package is
    committed twice; the manifest lists every file of both, so a one-sided edit fails here.
  * The bracket chord trap (an open multi-segment stroke draws a closing chord) is guarded in
    test_glass_icon_package.py, next to the packages it applies to.

Every check is a function over a repo root returning violations (empty == pass), with a "bites"
test that runs it on a mutated copy. This suite must never report a skip; SuiteNeverSkipsTests
guards it.

Run with:
    python3 -I -m unittest discover -s tests/ios_policy -v
"""

import ast
import hashlib
import json
import os
import shutil
import struct
import tempfile
import unittest

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))

IOS_CATALOG = "iOS/Nostromo/Assets.xcassets"
MAC_CATALOG = "macOS/Nostromo/Assets.xcassets"
CATALOGS = [IOS_CATALOG, MAC_CATALOG]
ACCENT = IOS_CATALOG + "/AccentColor.colorset/Contents.json"
PKGS = ["iOS/Nostromo/AppIcon.icon", "macOS/Nostromo/AppIcon.icon"]
SVG = "macOS/icon/nostromo-icon.svg"
GLYPH = "macOS/icon/nostromo-glyph.svg"
SHEET = "macOS/icon/preview/glass-appearances.png"
MANIFEST = "macOS/icon/icon-manifest.json"
GENERATOR = "macOS/icon/build-icon.sh"
STALE_COPY = "macOS/icon/AppIcon.appiconset"
STALE_COPIES = [STALE_COPY, "macOS/icon/AppIcon.icon", "macOS/icon/glass"]
MANIFEST_KEYS = ("ictool", "actool", "design_generation")

# The review sheet's pixel size, pinned (test_glass_icon_package.py pins the same figure to the generator).
SHEET_SIZE = (1648, 1544)

# Everything these checks read, relative to a repo root (what the bites tests clone).
TREE = CATALOGS + PKGS + [SVG, GLYPH, SHEET, MANIFEST]


# ------------------------------------------------------------------ helpers

def _path(root, rel):
    return os.path.join(root, *rel.split("/"))


def _bytes(root, rel):
    with open(_path(root, rel), "rb") as fh:
        return fh.read()


def _json(root, rel):
    return json.loads(_bytes(root, rel))


def _sha(data):
    return hashlib.sha256(data).hexdigest()


def png_header(data):
    """(width, height, bit depth, colour type) from the IHDR chunk, or None if not a PNG."""
    if data[:8] != b"\x89PNG\r\n\x1a\n" or data[12:16] != b"IHDR":
        return None
    w, h, depth, ctype = struct.unpack(">IIBB", data[16:26])
    return w, h, depth, ctype


def _package_files(root):
    """Repo-relative paths of every file in both packages."""
    found = []
    for pkg in PKGS:
        base = _path(root, pkg)
        for dirpath, _, names in os.walk(base):
            for name in names:
                found.append(os.path.relpath(os.path.join(dirpath, name), root).replace(os.sep, "/"))
    return sorted(found)


# ------------------------------------------------------------------ checks

def check_no_classic_set(root):
    """No AppIcon.appiconset in either catalog (actool would silently prefer the .icon over it); both
    catalogs still exist and parse, and the iOS one still holds the accent colour."""
    v = []
    for cat in CATALOGS:
        if not os.path.isdir(_path(root, cat)):
            v.append("%s is missing: it still holds the app's other assets" % cat)
            continue
        try:
            _json(root, cat + "/Contents.json")
        except (OSError, ValueError) as exc:
            v.append("%s/Contents.json is missing or not valid JSON: %s" % (cat, exc))
        for dirpath, dirnames, _ in os.walk(_path(root, cat)):
            for name in dirnames:
                if name.endswith(".appiconset"):
                    v.append("%s/%s exists: actool silently prefers the AppIcon.icon over it, so it would be "
                             "dead weight that looks live" % (os.path.relpath(dirpath, root).replace(os.sep, "/"), name))
    if not os.path.isfile(_path(root, ACCENT)):
        v.append("%s is missing: the iOS catalog must still hold AccentColor" % ACCENT)
    return v


def check_same_source(root):
    """The manifest names this SVG's hash and every generated file's current hash, and the tool versions."""
    v = []
    m = _json(root, MANIFEST)
    if m.get("source_sha256") != _sha(_bytes(root, SVG)):
        v.append("nostromo-icon.svg changed since icon-manifest.json was written: re-run %s" % GENERATOR)
    for key in MANIFEST_KEYS:
        if key not in m:
            v.append("icon-manifest.json has no %r: re-run %s" % (key, GENERATOR))
    outputs = m.get("outputs", {})
    for rel in _package_files(root) + [GLYPH, SHEET]:
        if rel not in outputs:
            v.append("%s is not in icon-manifest.json: re-run %s" % (rel, GENERATOR))
    for rel, digest in sorted(outputs.items()):
        if not os.path.isfile(_path(root, rel)):
            v.append("icon-manifest.json lists %s, which does not exist: re-run %s" % (rel, GENERATOR))
        elif _sha(_bytes(root, rel)) != digest:
            v.append("%s differs from icon-manifest.json: re-run %s" % (rel, GENERATOR))
    return v


def check_single_copy(root):
    """One home per icon: the stale macOS/icon copies (and the experiment's glass directory) must not come back."""
    return ["%s exists; the packages in the app directories are the only copies" % rel
            for rel in STALE_COPIES if os.path.exists(_path(root, rel))]


def check_glyph(root):
    text = _bytes(root, GLYPH).decode("utf-8")
    return ["glyph contains %r" % bad for bad in ("filter", "Gradient", "<image") if bad in text]


# --- accent colour: sRGB, WCAG 2 relative luminance, computed from the components only ---

def _component(value):
    s = str(value)
    return int(s, 16) / 255 if s.lower().startswith("0x") else float(s)


def _lin(c):
    return c / 12.92 if c <= 0.03928 else ((c + 0.055) / 1.055) ** 2.4


def luminance(rgb):
    r, g, b = (_lin(c) for c in rgb)
    return 0.2126 * r + 0.7152 * g + 0.0722 * b


def contrast(a, b):
    hi, lo = sorted((luminance(a), luminance(b)), reverse=True)
    return (hi + 0.05) / (lo + 0.05)


def _hex(h):
    return tuple(int(h[i:i + 2], 16) / 255 for i in (0, 2, 4))


WHITE, GROUPED, BLACK, DARK_GROUPED = _hex("FFFFFF"), _hex("F2F2F7"), _hex("000000"), _hex("1C1C1E")


def accent_colours(root):
    """(light, dark) sRGB triples; raises if either entry is missing."""
    light = dark = None
    for entry in _json(root, ACCENT).get("colors", []):
        if entry.get("idiom") != "universal" or entry.get("color", {}).get("color-space") != "srgb":
            continue
        comps = entry["color"]["components"]
        rgb = tuple(_component(comps[k]) for k in ("red", "green", "blue"))
        values = [a.get("value") for a in entry.get("appearances", [])]
        if values == ["dark"]:
            dark = rgb
        elif not values:
            light = rgb
    return light, dark


def check_accent(root):
    light, dark = accent_colours(root)
    if light is None or dark is None:
        return ["AccentColor needs a universal sRGB entry and a luminosity-dark one"]
    v = []
    floors = [("light accent on white", light, WHITE, 4.5), ("light accent on #F2F2F7", light, GROUPED, 4.5),
              ("white label on light accent", light, WHITE, 3.0),
              ("dark accent on black", dark, BLACK, 4.5), ("dark accent on #1C1C1E", dark, DARK_GROUPED, 4.5),
              ("white label on dark accent", dark, WHITE, 3.0)]
    for name, fg, bg, floor in floors:
        ratio = contrast(fg, bg)
        if ratio < floor:
            v.append("%s is %.2f:1, below %.1f:1" % (name, ratio, floor))
    return v


ALL_CHECKS = [check_no_classic_set, check_same_source, check_single_copy, check_glyph, check_accent]


# ------------------------------------------------------------------ tests

class Clone:
    """A temp copy of just the files the checks read; mutate it, never the repo."""

    def __enter__(self):
        self.root = tempfile.mkdtemp(prefix="icon-assets-")
        for rel in TREE:
            src = _path(REPO_ROOT, rel)
            if os.path.isdir(src):
                shutil.copytree(src, _path(self.root, rel))
            elif os.path.isfile(src):
                os.makedirs(os.path.dirname(_path(self.root, rel)), exist_ok=True)
                shutil.copy(src, _path(self.root, rel))
        return self

    def __exit__(self, *exc):
        shutil.rmtree(self.root, ignore_errors=True)

    def edit(self, rel, fn):
        p = _path(self.root, rel)
        before = open(p, "rb").read()
        after = fn(before)
        assert after != before, "mutation of %s changed nothing" % rel
        open(p, "wb").write(after)


def _flip_last_byte(data):
    return data[:-1] + bytes([data[-1] ^ 0xFF])


class RealRepoTests(unittest.TestCase):
    def test_every_check_passes_on_the_repo(self):
        for check in ALL_CHECKS:
            self.assertEqual(check(REPO_ROOT), [], check.__name__)

    def test_accent_contrast_figures(self):
        light, dark = accent_colours(REPO_ROOT)
        self.assertEqual(round(contrast(light, WHITE), 2), 5.25)
        self.assertEqual(round(contrast(light, GROUPED), 2), 4.70)
        self.assertEqual(round(contrast(dark, DARK_GROUPED), 2), 5.23)
        self.assertEqual(round(contrast(dark, BLACK), 2), 6.46)
        self.assertEqual(round(contrast(dark, WHITE), 2), 3.25)

    def test_png_header_reads_a_known_png(self):
        self.assertEqual(png_header(_bytes(REPO_ROOT, SHEET)), SHEET_SIZE + (8, 2))
        self.assertIsNone(png_header(b"not a png at all, just text"))


class BitesTests(unittest.TestCase):
    def assertBites(self, check, rel, mutate, fragment):
        with Clone() as c:
            self.assertEqual(check(c.root), [], "clone must start clean")
            c.edit(rel, mutate)
            found = check(c.root)
            self.assertTrue(any(fragment in x for x in found), "%s did not flag %r: %r" % (check.__name__, fragment, found))

    def test_classic_set_in_the_ios_catalog_bites(self):
        with Clone() as c:
            self.assertEqual(check_no_classic_set(c.root), [], "clone must start clean")
            os.makedirs(_path(c.root, IOS_CATALOG + "/AppIcon.appiconset"))
            found = check_no_classic_set(c.root)
            self.assertTrue(any("AppIcon.appiconset" in x and IOS_CATALOG in x for x in found), found)

    def test_classic_set_in_the_mac_catalog_bites(self):
        with Clone() as c:
            os.makedirs(_path(c.root, MAC_CATALOG + "/AppIcon.appiconset"))
            found = check_no_classic_set(c.root)
            self.assertTrue(any("AppIcon.appiconset" in x and MAC_CATALOG in x for x in found), found)

    def test_missing_mac_catalog_bites(self):
        with Clone() as c:
            shutil.rmtree(_path(c.root, MAC_CATALOG))
            self.assertTrue(any(MAC_CATALOG + " is missing" in x for x in check_no_classic_set(c.root)))

    def test_unparseable_catalog_bites(self):
        self.assertBites(check_no_classic_set, IOS_CATALOG + "/Contents.json", lambda d: d + b"{", "not valid JSON")

    def test_missing_accent_colour_bites(self):
        with Clone() as c:
            shutil.rmtree(_path(c.root, IOS_CATALOG + "/AccentColor.colorset"))
            self.assertTrue(any("AccentColor" in x for x in check_no_classic_set(c.root)))

    def test_changed_package_byte_bites(self):
        for pkg in PKGS:
            self.assertBites(check_same_source, pkg + "/Assets/glow.svg", _flip_last_byte,
                             pkg + "/Assets/glow.svg differs")
        self.assertBites(check_same_source, PKGS[1] + "/icon.json", lambda d: d + b" ", "icon.json differs")

    def test_changed_master_bites(self):
        self.assertBites(check_same_source, SVG, lambda d: d + b"<!-- edited -->\n", "nostromo-icon.svg changed")

    def test_stale_manifest_message_names_the_generator(self):
        self.assertBites(check_same_source, SVG, lambda d: d + b"<!-- edited -->\n", GENERATOR)

    def test_manifest_lists_missing_file_bites(self):
        def add(data):
            doc = json.loads(data)
            doc["outputs"]["macOS/icon/ghost.png"] = "0" * 64
            return json.dumps(doc).encode()
        self.assertBites(check_same_source, MANIFEST, add, "which does not exist")

    def test_unlisted_package_file_bites(self):
        with Clone() as c:
            shutil.copy(_path(c.root, PKGS[0] + "/Assets/reticle.svg"), _path(c.root, PKGS[0] + "/Assets/extra.svg"))
            self.assertTrue(any(PKGS[0] + "/Assets/extra.svg is not in icon-manifest.json" in x
                                for x in check_same_source(c.root)))

    def test_manifest_missing_a_tool_or_generation_key_bites(self):
        for key in MANIFEST_KEYS:
            def drop(data, key=key):
                doc = json.loads(data)
                del doc[key]
                return json.dumps(doc).encode()
            self.assertBites(check_same_source, MANIFEST, drop, "has no %r" % key)

    def test_changed_glyph_and_sheet_bite(self):
        self.assertBites(check_same_source, GLYPH, lambda d: d + b" ", "nostromo-glyph.svg differs")
        self.assertBites(check_same_source, SHEET, _flip_last_byte, "glass-appearances.png differs")

    def test_stale_copy_bites(self):
        for rel in STALE_COPIES:
            with Clone() as c:
                self.assertEqual(check_single_copy(c.root), [], "clone must start clean")
                os.makedirs(_path(c.root, rel))
                self.assertTrue(any(rel in x for x in check_single_copy(c.root)), rel)

    def test_glyph_with_filter_gradient_or_image_bites(self):
        for bad in (b"<filter/>", b"<linearGradient/>", b"<image/>"):
            self.assertBites(check_glyph, GLYPH, lambda d, bad=bad: d + bad, "glyph contains")

    def test_accent_too_light_bites(self):
        def lighten(data):
            doc = json.loads(data)
            doc["colors"][0]["color"]["components"].update(red="0x34", green="0xE2", blue="0xC2")
            return json.dumps(doc).encode()
        self.assertBites(check_accent, ACCENT, lighten, "light accent on white")

    def test_accent_missing_dark_bites(self):
        def drop(data):
            doc = json.loads(data)
            doc["colors"] = doc["colors"][:1]
            return json.dumps(doc).encode()
        self.assertBites(check_accent, ACCENT, drop, "needs a universal sRGB entry")


class SuiteNeverSkipsTests(unittest.TestCase):
    """Source-level guard (via ast, so this docstring may name what it forbids) that this module
    defines no skip decorator and makes no skipTest call."""

    def test_this_module_defines_no_skip_decorator_or_skipTest_call(self):
        tree = ast.parse(open(__file__, encoding="utf-8").read())
        for node in ast.walk(tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                for dec in node.decorator_list:
                    self.assertNotIn("skip", ast.dump(dec).lower(), f"{node.name} has a skip decorator")
            if isinstance(node, ast.Call):
                name = getattr(node.func, "attr", None) or getattr(node.func, "id", None)
                self.assertNotEqual(name, "skipTest", "a skipTest(...) call was found")


if __name__ == "__main__":
    unittest.main()
