"""Glass icon experiment: the layered Icon Composer package is well-formed, derived from the one
SVG, and not wired into either app.

Pure standard library; never runs ictool or actool (the Linux runners have neither). The package
is `macOS/icon/glass/NostromoGlass.icon`, written by `macOS/icon/glass/build-glass-icon.sh`.

Why these checks exist: the `.icon` format has no published schema, and its tools fail silently.
  * An unknown key in `icon.json` is ignored without an error, so a typo'd key renders the same as
    no key. `ALLOWED_KEYS` is exactly what `GLASS_SPEC` writes (each proven live in a render).
  * `ictool` drops a layer whose `image-name` file is missing without an error. Only `actool`
    complains, and then compiles nothing. `check_assets` catches that without either tool.
  * `actool` silently prefers an `.icon` over a same-named appiconset, so the package is named
    NostromoGlass and `check_not_wired` keeps it out of both apps.

Every check is a function over a repo root returning violations (empty == pass), with a "bites"
test that runs it on a mutated copy. This suite must never report a skip; SuiteNeverSkipsTests
guards it.

Run with:
    python3 -I -m unittest discover -s tests/ios_policy -v
"""

import ast
import hashlib
import importlib.util
import json
import os
import re
import shutil
import struct
import tempfile
import unittest
import xml.etree.ElementTree as ET

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))

SVG = "macOS/icon/nostromo-icon.svg"
TOOLS = "macOS/icon/icon_tools.py"
GLASS_DIR = "macOS/icon/glass"
PKG = GLASS_DIR + "/NostromoGlass.icon"
ICON_JSON = PKG + "/icon.json"
ASSETS = PKG + "/Assets"
MANIFEST = GLASS_DIR + "/glass-manifest.json"
SHEET = "macOS/icon/preview/glass-appearances.png"
PBXPROJS = ["macOS/Nostromo.xcodeproj/project.pbxproj", "iOS/Nostromo.xcodeproj/project.pbxproj"]
APP_DIRS = ["macOS/Nostromo", "iOS/Nostromo", "macOS/Nostromo.xcodeproj", "iOS/Nostromo.xcodeproj"]

# Every key GLASS_SPEC writes into icon.json, and nothing else (see the module docstring).
ALLOWED_KEYS = {
    "fill", "linear-gradient", "groups", "layers", "specular", "shadow", "kind", "opacity",
    "translucency", "enabled", "value", "image-name", "glass", "fill-specializations",
    "hidden-specializations", "appearance", "solid", "supported-platforms", "circles", "squares",
}
APPEARANCES = {"tinted"}  # `clear` is rejected by ictool; light/dark are valid but not written
SHADOW_KINDS = {"neutral", "layer-color"}
SVG_NS = "http://www.w3.org/2000/svg"

# The sheet: 16 px padding; row 1 six 256 px renditions (6 * 272 + 16 = 1648 wide); row 2 the 8x
# small sizes (16, 32, 58, 87); row 3 the generation-26 pair. Height 16 + 272 + (696 + 16) + 272.
SHEET_SIZE = (1648, 1272)

TREE = [SVG, TOOLS, GLASS_DIR, SHEET] + PBXPROJS


# ------------------------------------------------------------------ helpers

def _path(root, rel):
    return os.path.join(root, *rel.split("/"))


def _bytes(root, rel):
    with open(_path(root, rel), "rb") as fh:
        return fh.read()


def _text(root, rel):
    return _bytes(root, rel).decode("utf-8")


def _json(root, rel):
    return json.loads(_text(root, rel))


def _sha(data):
    return hashlib.sha256(data).hexdigest()


def _asset_names(root):
    return sorted(os.listdir(_path(root, ASSETS))) if os.path.isdir(_path(root, ASSETS)) else []


def _package_files(root):
    return [ICON_JSON] + [ASSETS + "/" + n for n in _asset_names(root)]


def _walk_keys(node, found):
    if isinstance(node, dict):
        for k, v in node.items():
            found.add(k)
            _walk_keys(v, found)
    elif isinstance(node, list):
        for item in node:
            _walk_keys(item, found)


def _walk_dicts(node):
    if isinstance(node, dict):
        yield node
        for v in node.values():
            yield from _walk_dicts(v)
    elif isinstance(node, list):
        for item in node:
            yield from _walk_dicts(item)


def _master_by_id(root, ident):
    for el in ET.fromstring(_bytes(root, SVG)).iter():
        if el.get("id") == ident:
            return el
    raise KeyError(ident)


def _asset_by_id(root, name, ident):
    for el in ET.fromstring(_bytes(root, ASSETS + "/" + name)).iter():
        if el.get("id") == ident:
            return el
    return None


def _load_tools(root):
    spec = importlib.util.spec_from_file_location("icon_tools_under_test", _path(root, TOOLS))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def _png_size(data):
    if data[:8] != b"\x89PNG\r\n\x1a\n" or data[12:16] != b"IHDR":
        return None
    return struct.unpack(">II", data[16:24])


# ------------------------------------------------------------------ checks

def check_package_parses(root):
    v = []
    try:
        doc = _json(root, ICON_JSON)
    except (OSError, ValueError) as exc:
        return ["icon.json is missing or not valid JSON: %s" % exc]
    keys = set()
    _walk_keys(doc, keys)
    for k in sorted(keys - ALLOWED_KEYS):
        v.append("icon.json uses key %r, which is not in ALLOWED_KEYS: the renderer would ignore a typo" % k)
    for d in _walk_dicts(doc):
        if "appearance" in d and d["appearance"] not in APPEARANCES:
            v.append("appearance %r is not one ictool was shown to accept here" % d["appearance"])
        if "kind" in d and d["kind"] not in SHADOW_KINDS:
            v.append("shadow kind %r is not one of %s" % (d["kind"], sorted(SHADOW_KINDS)))
    if not doc.get("groups"):
        v.append("icon.json has no groups")
    return v


def check_assets(root):
    """Every image-name is a file in Assets/, every file there is referenced, names are plain."""
    v = []
    try:
        doc = _json(root, ICON_JSON)
    except (OSError, ValueError):
        return ["icon.json is missing or not valid JSON"]
    referenced = {d["image-name"] for d in _walk_dicts(doc) if "image-name" in d}
    present = set(_asset_names(root))
    for name in sorted(referenced):
        if "/" in name or ".." in name:
            v.append("image-name %r is not a plain file name" % name)
        elif name not in present:
            v.append("image-name %r has no file in Assets/ (ictool would drop the layer silently)" % name)
    for name in sorted(present - referenced):
        v.append("Assets/%s is not referenced by any layer" % name)
    return v


def check_no_network(root):
    v = []
    files = [ICON_JSON] + [ASSETS + "/" + n for n in _asset_names(root)]
    for rel in files:
        try:
            text = _text(root, rel)
        except OSError:
            continue
        for url in re.findall(r"https?://[^\s\"'<>)]+", text):
            if url != SVG_NS:
                v.append("%s references %s" % (rel, url))
        for pattern, why in ((r"<image\b", "<image"), (r"@import", "@import"), (r"<text\b", "<text")):
            if re.search(pattern, text):
                v.append("%s contains %s" % (rel, why))
        for href in re.findall(r"href\s*=\s*[\"']([^\"']*)[\"']", text):
            if not href.startswith("#"):
                v.append("%s has an href that is not local: %s" % (rel, href))
        for ref in re.findall(r"url\(([^)]*)\)", text):
            if not ref.startswith("#"):
                v.append("%s has url(%s) that is not local" % (rel, ref))
    return v


def check_mark_kept(root):
    v = []
    try:
        bracket = _master_by_id(root, "bracket")
        got = _asset_by_id(root, "frame.svg", "bracket")
        if got is None:
            v.append("frame.svg has no #bracket")
        else:
            for attr in ("d", "stroke", "stroke-width"):
                if got.get(attr) != bracket.get(attr):
                    v.append("frame.svg bracket %s %r differs from the master's %r"
                             % (attr, got.get(attr), bracket.get(attr)))
        dot, got_dot = _master_by_id(root, "dot"), _asset_by_id(root, "dot.svg", "dot")
        if got_dot is None:
            v.append("dot.svg has no #dot")
        else:
            for attr in ("cx", "cy", "r", "fill"):
                if got_dot.get(attr) != dot.get(attr):
                    v.append("dot.svg %s %r differs from the master's %r" % (attr, got_dot.get(attr), dot.get(attr)))
        stops = [s.get("stop-color") for s in _master_by_id(root, "bg").iter("{%s}stop" % SVG_NS)]
        want = ["srgb:%.5f,%.5f,%.5f,1.00000" % tuple(int(c.lstrip("#")[i:i + 2], 16) / 255 for i in (0, 2, 4))
                for c in stops]
        if _json(root, ICON_JSON).get("fill", {}).get("linear-gradient") != want:
            v.append("icon.json background gradient differs from #bg's stops %s" % stops)
    except (OSError, KeyError, ValueError, ET.ParseError) as exc:
        v.append("could not compare the package with the master: %r" % exc)
    return v


def check_generator_reproduces_package(root):
    """The committed package is byte-identical to what `glass-layers` derives from the master."""
    v = []
    tmp = tempfile.mkdtemp()
    try:
        out = os.path.join(tmp, "NostromoGlass.icon")
        _load_tools(root).make_glass_layers(_path(root, SVG), out)
        want = {"icon.json": open(os.path.join(out, "icon.json"), "rb").read()}
        for n in os.listdir(os.path.join(out, "Assets")):
            want["Assets/" + n] = open(os.path.join(out, "Assets", n), "rb").read()
        have = {rel[len(PKG) + 1:]: _bytes(root, rel) for rel in _package_files(root)}
        for name in sorted(set(want) | set(have)):
            if name not in have:
                v.append("%s is derived by the generator but not committed" % name)
            elif name not in want:
                v.append("%s is committed but the generator does not write it" % name)
            elif want[name] != have[name]:
                v.append("%s differs from the generator's output: re-run build-glass-icon.sh "
                         "(or update GLASS_SPEC if it was tuned in Icon Composer)" % name)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    return v


def check_glass_manifest(root):
    v = []
    m = _json(root, MANIFEST)
    if m.get("source_sha256") != _sha(_bytes(root, SVG)):
        v.append("nostromo-icon.svg changed since glass-manifest.json was written: re-run build-glass-icon.sh")
    outputs = m.get("outputs", {})
    for rel in _package_files(root) + [SHEET]:
        if rel not in outputs:
            v.append("%s is not in glass-manifest.json" % rel)
    for rel, digest in sorted(outputs.items()):
        if not os.path.isfile(_path(root, rel)):
            v.append("glass-manifest.json lists %s, which does not exist" % rel)
        elif _sha(_bytes(root, rel)) != digest:
            v.append("%s differs from glass-manifest.json: re-run build-glass-icon.sh" % rel)
    return v


def check_not_wired(root):
    v = []
    for rel in PBXPROJS:
        if os.path.isfile(_path(root, rel)):
            text = _text(root, rel)
            for needle in (".icon", "NostromoGlass"):
                if needle in text:
                    v.append("%s mentions %s: the glass package must not be wired in" % (rel, needle))
    for d in APP_DIRS:
        for dirpath, dirnames, _ in os.walk(_path(root, d)):
            for name in dirnames:
                if name.endswith(".icon"):
                    v.append("%s/%s is inside an app directory" % (os.path.relpath(dirpath, root), name))
    return v


def check_preview(root):
    try:
        size = _png_size(_bytes(root, SHEET))
    except OSError:
        return ["%s is missing" % SHEET]
    if size != SHEET_SIZE:
        return ["%s is %r, the sheet layout implies %r" % (SHEET, size, SHEET_SIZE)]
    return []


# ------------------------------------------------------------------ tests

class GlassIconTests(unittest.TestCase):
    def test_package_parses(self):
        self.assertEqual(check_package_parses(REPO_ROOT), [])

    def test_assets(self):
        self.assertEqual(check_assets(REPO_ROOT), [])

    def test_no_network(self):
        self.assertEqual(check_no_network(REPO_ROOT), [])

    def test_mark_kept(self):
        self.assertEqual(check_mark_kept(REPO_ROOT), [])

    def test_generator_reproduces_package(self):
        self.assertEqual(check_generator_reproduces_package(REPO_ROOT), [])

    def test_glass_manifest(self):
        self.assertEqual(check_glass_manifest(REPO_ROOT), [])

    def test_not_wired(self):
        self.assertEqual(check_not_wired(REPO_ROOT), [])

    def test_preview(self):
        self.assertEqual(check_preview(REPO_ROOT), [])


class BitesTests(unittest.TestCase):
    """Each check must fail on a mutated copy of the tree."""

    def setUp(self):
        self.root = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.root, True)
        for rel in TREE:
            src, dst = _path(REPO_ROOT, rel), _path(self.root, rel)
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            if os.path.isdir(src):
                shutil.copytree(src, dst)
            else:
                shutil.copy(src, dst)

    def edit(self, rel, fn):
        text = _text(self.root, rel)
        new = fn(text)
        self.assertNotEqual(new, text, "mutation changed nothing")
        with open(_path(self.root, rel), "w", encoding="utf-8") as fh:
            fh.write(new)

    def assertBites(self, check, *needles):
        found = check(self.root)
        self.assertTrue(found, "%s passed on a mutated copy" % check.__name__)
        for needle in needles:
            self.assertTrue(any(needle in line for line in found), "%r not in %r" % (needle, found))

    def test_copy_is_clean(self):
        for check in (check_package_parses, check_assets, check_no_network, check_mark_kept,
                      check_generator_reproduces_package, check_glass_manifest, check_not_wired,
                      check_preview):
            self.assertEqual(check(self.root), [], check.__name__)

    def test_package_parses_bites_on_typo_key(self):
        self.edit(ICON_JSON, lambda t: t.replace('"specular"', '"specualr"', 1))
        self.assertBites(check_package_parses, "specualr")

    def test_package_parses_bites_on_bad_appearance(self):
        self.edit(ICON_JSON, lambda t: t.replace('"tinted"', '"clear"', 1))
        self.assertBites(check_package_parses, "clear")

    def test_package_parses_bites_on_invalid_json(self):
        self.edit(ICON_JSON, lambda t: t + "{")
        self.assertBites(check_package_parses, "not valid JSON")

    def test_assets_bites_on_missing_file(self):
        os.remove(_path(self.root, ASSETS + "/dot.svg"))
        self.assertBites(check_assets, "dot.svg")

    def test_assets_bites_on_unreferenced_file(self):
        shutil.copy(_path(self.root, ASSETS + "/dot.svg"), _path(self.root, ASSETS + "/extra.svg"))
        self.assertBites(check_assets, "extra.svg")

    def test_assets_bites_on_path_in_name(self):
        self.edit(ICON_JSON, lambda t: t.replace('"dot.svg"', '"../dot.svg"', 1))
        self.assertBites(check_assets, "plain file name")

    def test_no_network_bites_on_remote_href(self):
        self.edit(ASSETS + "/dot.svg", lambda t: t.replace("<circle", '<image href="https://example.com/x.png"/><circle', 1))
        self.assertBites(check_no_network, "https://example.com")

    def test_no_network_bites_on_text(self):
        self.edit(ASSETS + "/dot.svg", lambda t: t.replace("<circle", "<text>x</text><circle", 1))
        self.assertBites(check_no_network, "<text")

    def test_no_network_bites_on_external_url_ref(self):
        self.edit(ASSETS + "/dot.svg", lambda t: t.replace('fill="#F5B23E"', 'fill="#F5B23E" filter="url(x.svg#f)"'))
        self.assertBites(check_no_network, "url(")

    def test_mark_kept_bites_on_bracket_stroke(self):
        self.edit(ASSETS + "/frame.svg", lambda t: t.replace('stroke-width="46"', 'stroke-width="40"'))
        self.assertBites(check_mark_kept, "stroke-width")

    def test_mark_kept_bites_on_dot_radius(self):
        self.edit(ASSETS + "/dot.svg", lambda t: t.replace('r="80"', 'r="70"'))
        self.assertBites(check_mark_kept, "dot.svg r")

    def test_mark_kept_bites_on_gradient(self):
        self.edit(ICON_JSON, lambda t: t.replace("0.07843", "0.17843"))
        self.assertBites(check_mark_kept, "gradient")

    def test_generator_bites_on_hand_edit(self):
        self.edit(ICON_JSON, lambda t: t.replace("0.4", "0.5", 1))
        self.assertBites(check_generator_reproduces_package, "icon.json differs")

    def test_generator_bites_on_master_change(self):
        self.edit(SVG, lambda t: t.replace('stroke-width="46"', 'stroke-width="50"'))
        self.assertBites(check_generator_reproduces_package, "frame.svg differs")

    def test_manifest_bites_on_changed_master(self):
        self.edit(SVG, lambda t: t + "<!-- touched -->\n")
        self.assertBites(check_glass_manifest, "build-glass-icon.sh")

    def test_manifest_bites_on_changed_file(self):
        self.edit(ASSETS + "/halo.svg", lambda t: t + "<!-- touched -->\n")
        self.assertBites(check_glass_manifest, "halo.svg differs")

    def test_manifest_bites_on_unlisted_file(self):
        self.edit(MANIFEST, lambda t: t.replace("macOS/icon/preview/glass-appearances.png", "macOS/icon/preview/other.png"))
        self.assertBites(check_glass_manifest, "glass-appearances.png is not in")

    def test_manifest_bites_on_missing_file(self):
        os.remove(_path(self.root, SHEET))
        self.assertBites(check_glass_manifest, "does not exist")

    def test_not_wired_bites_on_pbxproj_mention(self):
        self.edit(PBXPROJS[1], lambda t: t + "\n/* NostromoGlass.icon */\n")
        self.assertBites(check_not_wired, "NostromoGlass")

    def test_not_wired_bites_on_icon_in_app_dir(self):
        os.makedirs(_path(self.root, "iOS/Nostromo/AppIcon.icon"))
        self.assertBites(check_not_wired, "app directory")

    def test_preview_bites_on_wrong_size(self):
        with open(_path(self.root, SHEET), "r+b") as fh:
            fh.seek(16)
            fh.write(struct.pack(">I", 1000))
        self.assertBites(check_preview, "layout implies")

    def test_preview_bites_on_missing_file(self):
        os.remove(_path(self.root, SHEET))
        self.assertBites(check_preview, "missing")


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
