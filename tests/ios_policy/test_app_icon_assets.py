"""App icon assets: both asset catalogs came from the one SVG, and have the shape the platforms want.

Pure standard library; reads PNG headers and bytes, never renders (the runners have no
rsvg-convert). `macOS/icon/build-icon.sh` writes `macOS/icon/icon-manifest.json` with the sha256 of
`nostromo-icon.svg` and of every generated file; the recorded hashes are what prove both platforms
came from the same SVG by the same script. Editing the SVG without re-running the script, or
hand-editing a PNG, fails here.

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
import zlib

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))

IOS_SET = "iOS/Nostromo/Assets.xcassets/AppIcon.appiconset"
MAC_SET = "macOS/Nostromo/Assets.xcassets/AppIcon.appiconset"
ACCENT = "iOS/Nostromo/Assets.xcassets/AccentColor.colorset/Contents.json"
SVG = "macOS/icon/nostromo-icon.svg"
GLYPH = "macOS/icon/nostromo-glyph.svg"
PREVIEW = "macOS/icon/preview/small-sizes-8x.png"
MANIFEST = "macOS/icon/icon-manifest.json"
STALE_COPY = "macOS/icon/AppIcon.appiconset"

IOS_FILES = {"icon_1024.png": None, "icon_1024_dark.png": "dark", "icon_1024_tinted.png": "tinted"}
MAC_SIZES = {16, 32, 64, 128, 256, 512, 1024}
MAC_SLOTS = [  # (size, scale, file)
    ("16x16", "1x", "icon_16.png"), ("16x16", "2x", "icon_32.png"),
    ("32x32", "1x", "icon_32.png"), ("32x32", "2x", "icon_64.png"),
    ("128x128", "1x", "icon_128.png"), ("128x128", "2x", "icon_256.png"),
    ("256x256", "1x", "icon_256.png"), ("256x256", "2x", "icon_512.png"),
    ("512x512", "1x", "icon_512.png"), ("512x512", "2x", "icon_1024.png"),
]

# Everything these checks read, relative to a repo root (what the bites tests clone).
TREE = [IOS_SET, MAC_SET, ACCENT, SVG, GLYPH, PREVIEW, MANIFEST, STALE_COPY]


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


def _png_files(root, rel_dir):
    d = _path(root, rel_dir)
    return sorted(f for f in os.listdir(d) if f.endswith(".png")) if os.path.isdir(d) else []


# ------------------------------------------------------------------ checks

def check_ios_catalog(root):
    """Exactly the light, dark and tinted 1024 entries; each file exists, 1024 x 1024; light is RGB 8-bit."""
    v = []
    images = _json(root, IOS_SET + "/Contents.json").get("images", [])
    seen = {}
    for img in images:
        appearances = [a.get("value") for a in img.get("appearances", [])]
        key = appearances[0] if appearances else None
        if img.get("idiom") != "universal" or img.get("platform") != "ios" or img.get("size") != "1024x1024":
            v.append("iOS entry is not universal/ios/1024x1024: %r" % (img,))
        if key in seen:
            v.append("iOS catalog has two %r entries" % (key,))
        seen[key] = img.get("filename")
    if seen != {None: "icon_1024.png", "dark": "icon_1024_dark.png", "tinted": "icon_1024_tinted.png"}:
        v.append("iOS catalog entries are %r, want light, dark and tinted 1024" % (seen,))
    for name in IOS_FILES:
        p = _path(root, IOS_SET + "/" + name)
        if not os.path.isfile(p):
            v.append("iOS catalog is missing %s" % name)
            continue
        hdr = png_header(_bytes(root, IOS_SET + "/" + name))
        if hdr is None or hdr[:2] != (1024, 1024):
            v.append("%s is not a 1024 x 1024 PNG (%r)" % (name, hdr))
    return v


def check_ios_light_opaque(root):
    """The light master has no alpha channel: PNG colour type 2, 8-bit."""
    hdr = png_header(_bytes(root, IOS_SET + "/icon_1024.png"))
    if hdr is None:
        return ["iOS light master is not a PNG"]
    if hdr[2:] != (8, 2):
        return ["iOS light master is bit depth %d, colour type %d; want 8-bit colour type 2 (no alpha)" % hdr[2:]]
    return []


def check_mac_catalog(root):
    """Ten slots as the script writes them, seven files, each square at its size."""
    v = []
    images = _json(root, MAC_SET + "/Contents.json").get("images", [])
    got = [(i.get("size"), i.get("scale"), i.get("filename")) for i in images]
    if got != MAC_SLOTS or any(i.get("idiom") != "mac" for i in images):
        v.append("Mac catalog slots are %r, want the ten in MAC_SLOTS" % (got,))
    files = _png_files(root, MAC_SET)
    if files != sorted("icon_%d.png" % s for s in MAC_SIZES):
        v.append("Mac catalog files are %r, want icon_{16,32,64,128,256,512,1024}.png" % (files,))
    for size in MAC_SIZES:
        name = "icon_%d.png" % size
        if name in files:
            hdr = png_header(_bytes(root, MAC_SET + "/" + name))
            if hdr is None or hdr[:2] != (size, size):
                v.append("%s is not %d x %d (%r)" % (name, size, size, hdr))
    return v


def check_same_source(root):
    """The manifest names this SVG's hash and every generated file's current hash, and nothing else."""
    v = []
    m = _json(root, MANIFEST)
    if m.get("source_sha256") != _sha(_bytes(root, SVG)):
        v.append("nostromo-icon.svg changed since icon-manifest.json was written: re-run macOS/icon/build-icon.sh")
    outputs = m.get("outputs", {})
    expected = ([IOS_SET + "/" + f for f in _png_files(root, IOS_SET)]
                + [MAC_SET + "/" + f for f in _png_files(root, MAC_SET)] + [GLYPH, PREVIEW])
    for rel in expected:
        if rel not in outputs:
            v.append("%s is not in icon-manifest.json" % rel)
    for rel, digest in sorted(outputs.items()):
        if not os.path.isfile(_path(root, rel)):
            v.append("icon-manifest.json lists %s, which does not exist" % rel)
        elif _sha(_bytes(root, rel)) != digest:
            v.append("%s differs from icon-manifest.json: re-run macOS/icon/build-icon.sh" % rel)
    return v


def check_single_copy(root):
    """One catalog per platform: the stale macOS/icon/AppIcon.appiconset must not come back."""
    return ["%s exists; the catalogs are the only copies" % STALE_COPY] if os.path.exists(_path(root, STALE_COPY)) else []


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


ALL_CHECKS = [check_ios_catalog, check_ios_light_opaque, check_mac_catalog, check_same_source,
              check_single_copy, check_glyph, check_accent]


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


def _set_colour_type(data, ctype):
    """Rewrite IHDR colour type (and its CRC); the data is then wrong for the type, which is enough here."""
    body = bytearray(data[12:29])
    body[13] = ctype
    crc = struct.pack(">I", zlib.crc32(bytes(body)) & 0xFFFFFFFF)
    return data[:12] + bytes(body) + crc + data[33:]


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
        self.assertEqual(png_header(_bytes(REPO_ROOT, IOS_SET + "/icon_1024.png")), (1024, 1024, 8, 2))
        self.assertIsNone(png_header(b"not a png at all, just text"))


class BitesTests(unittest.TestCase):
    def assertBites(self, check, rel, mutate, fragment):
        with Clone() as c:
            self.assertEqual(check(c.root), [], "clone must start clean")
            c.edit(rel, mutate)
            found = check(c.root)
            self.assertTrue(any(fragment in x for x in found), "%s did not flag %r: %r" % (check.__name__, fragment, found))

    def test_catalog_missing_slot_bites(self):
        def drop_tinted(data):
            doc = json.loads(data)
            doc["images"] = doc["images"][:2]
            return json.dumps(doc).encode()
        self.assertBites(check_ios_catalog, IOS_SET + "/Contents.json", drop_tinted, "want light, dark and tinted")

    def test_ios_missing_file_bites(self):
        with Clone() as c:
            os.remove(_path(c.root, IOS_SET + "/icon_1024_dark.png"))
            self.assertTrue(any("missing icon_1024_dark.png" in x for x in check_ios_catalog(c.root)))

    def test_ios_wrong_size_bites(self):
        def shrink(data):
            body = bytearray(data[12:29])
            body[4:8] = struct.pack(">I", 512)
            return data[:12] + bytes(body) + struct.pack(">I", zlib.crc32(bytes(body)) & 0xFFFFFFFF) + data[33:]
        self.assertBites(check_ios_catalog, IOS_SET + "/icon_1024_tinted.png", shrink, "not a 1024 x 1024 PNG")

    def test_light_master_with_alpha_bites(self):
        self.assertBites(check_ios_light_opaque, IOS_SET + "/icon_1024.png",
                         lambda d: _set_colour_type(d, 6), "colour type 6")

    def test_mac_missing_slot_bites(self):
        def drop(data):
            doc = json.loads(data)
            doc["images"].pop()
            return json.dumps(doc).encode()
        self.assertBites(check_mac_catalog, MAC_SET + "/Contents.json", drop, "Mac catalog slots")

    def test_mac_missing_file_bites(self):
        with Clone() as c:
            os.remove(_path(c.root, MAC_SET + "/icon_64.png"))
            self.assertTrue(any("Mac catalog files" in x for x in check_mac_catalog(c.root)))

    def test_mac_wrong_size_bites(self):
        def swap(data):
            body = bytearray(data[12:29])
            body[0:4] = struct.pack(">I", 17)
            return data[:12] + bytes(body) + struct.pack(">I", zlib.crc32(bytes(body)) & 0xFFFFFFFF) + data[33:]
        self.assertBites(check_mac_catalog, MAC_SET + "/icon_128.png", swap, "icon_128.png is not")

    def test_changed_png_byte_bites(self):
        self.assertBites(check_same_source, MAC_SET + "/icon_512.png", _flip_last_byte, "icon_512.png differs")

    def test_changed_svg_bites(self):
        self.assertBites(check_same_source, SVG, lambda d: d + b"<!-- edited -->\n", "nostromo-icon.svg changed")

    def test_manifest_lists_missing_file_bites(self):
        def add(data):
            doc = json.loads(data)
            doc["outputs"]["macOS/icon/ghost.png"] = "0" * 64
            return json.dumps(doc).encode()
        self.assertBites(check_same_source, MANIFEST, add, "which does not exist")

    def test_unlisted_png_bites(self):
        with Clone() as c:
            shutil.copy(_path(c.root, MAC_SET + "/icon_16.png"), _path(c.root, MAC_SET + "/icon_extra.png"))
            self.assertTrue(any("icon_extra.png is not in icon-manifest.json" in x for x in check_same_source(c.root)))

    def test_changed_glyph_and_preview_bite(self):
        self.assertBites(check_same_source, GLYPH, lambda d: d + b" ", "nostromo-glyph.svg differs")
        self.assertBites(check_same_source, PREVIEW, _flip_last_byte, "small-sizes-8x.png differs")

    def test_stale_copy_bites(self):
        with Clone() as c:
            os.makedirs(_path(c.root, STALE_COPY))
            self.assertTrue(check_single_copy(c.root))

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
