"""The shipped glass icon: both `AppIcon.icon` packages are well-formed, derived from the one SVG,
identical to each other, and wired into each app's Resources phase.

Pure standard library; never runs ictool or actool (the Linux runners have neither). The packages
are `iOS/Nostromo/AppIcon.icon` and `macOS/Nostromo/AppIcon.icon`, written by
`macOS/icon/build-icon.sh` (through `macOS/icon/icon_tools.py glass-layers`). The manifest and the
classic-set checks live in test_app_icon_assets.py.

What changed: this was the experiment's guard (a package named NostromoGlass, kept out of both
apps). The package now ships as the apps' icon, so the guard flipped from "not wired" to "wired",
and three traps the shipping exposed are pinned here.

Why these checks exist: the `.icon` format has no published schema, and its tools fail silently.
  * An unknown key in `icon.json` is ignored without an error, so a typo'd key renders the same as
    no key. `ALLOWED_KEYS` is exactly what `GLASS_SPEC` writes (each proven live in a render).
  * `ictool` drops a layer whose `image-name` file is missing without an error. Only `actool`
    complains, and then compiles nothing. `check_assets` catches that without either tool.
  * `actool` silently prefers an `.icon` over a same-named `AppIcon.appiconset`: the old classic
    set is shadowed, never used, and never warns. `check_wired` keeps the package named AppIcon in
    each app's Resources phase (a package that is not in the phase is not compiled at all, and
    the app ships with no icon), and test_app_icon_assets.py's `check_no_classic_set` keeps the
    shadowed sets from coming back.
  * The bracket chord trap: an open multi-segment stroked subpath (`M a L b L c`) renders a visible
    closing chord from its last point back to its first, in the generation-26 glass render and in
    actool's flattened iOS and macOS fallback. The shipped bracket is split into one-segment
    subpaths, pixel-identical at generation 27. `check_mark_kept` pins that split against the
    master, and `check_no_open_polyline` forbids an unsplit path in any asset.
  * The two copies: each Xcode project builds from its own app directory, so the package exists
    twice. `check_copies_identical` and the generator check keep them byte-identical to each other
    and to what the generator derives.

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
GENERATOR = "macOS/icon/build-icon.sh"
PKGS = ["iOS/Nostromo/AppIcon.icon", "macOS/Nostromo/AppIcon.icon"]
SHEET = "macOS/icon/preview/glass-appearances.png"
REMOVED_GLASS_DIR = "macOS/icon/glass"
IOS_PBXPROJ = "iOS/Nostromo.xcodeproj/project.pbxproj"
MAC_PBXPROJ = "macOS/Nostromo.xcodeproj/project.pbxproj"
PBXPROJS = [MAC_PBXPROJ, IOS_PBXPROJ]
APP_DIRS = ["macOS/Nostromo", "iOS/Nostromo", "macOS/Nostromo.xcodeproj", "iOS/Nostromo.xcodeproj"]
IOS_EXTENSION_RESOURCES_PHASE = "BT1800000000000000000006"  # NostromoNotificationService's Resources phase

# Every key GLASS_SPEC writes into icon.json, and nothing else (see the module docstring).
ALLOWED_KEYS = {
    "fill", "linear-gradient", "groups", "layers", "specular", "shadow", "kind", "opacity",
    "translucency", "enabled", "value", "image-name", "glass", "fill-specializations",
    "hidden-specializations", "appearance", "solid", "supported-platforms", "circles", "squares",
}
APPEARANCES = {"tinted"}  # `clear` is rejected by ictool; light/dark are valid but not written
SHADOW_KINDS = {"neutral", "layer-color", "none"}  # "none" is the star groups
SVG_NS = "http://www.w3.org/2000/svg"

# The review sheet, pinned as a literal so a layout change is a deliberate edit here. Computed from
# icon_tools.glass_sheet_layout(): 16 px padding; width is row 1, six 256 px renditions
# (16 + 6 * 272 = 1648); height is 16 + 272 (row 1) + (696 + 16) (row 2, the 8x small sizes)
# + 272 (row 3, the generation-26 pair) + (256 + 16) (row 4, the real Mac 16 and 32 px fallbacks
# at 8x and the iOS 120 px fallback at 2x) = 1544.
SHEET_SIZE = (1648, 1544)

# The layered icon is at most four groups (Icon Composer's limit; actool rejects a fifth), and the
# starfield is pinned: layer -> (circle count, sha256 of the committed file). A star layer changes only by a
# deliberate edit here, so a change of the generator's integer RNG or tier settings cannot slip through
# by regenerating both the layers and the generator check.
MAX_GROUPS = 4
STAR_LAYERS = {
    "stars-fg": (7, "39c5e9c6257107e4e34456b34aaf5c0ea377b073325a5727a1d2cdea2c9dfe63"),
    "stars-near": (18, "36c5008da3eeb64e880849fae231f2fae63b6ef842bd2d1a7fb2b03c18a33abf"),
    "stars-mid": (60, "54446a6f10b0a5ad02cece08ced768db44f8be48450e5e56fa022ea61cea5329"),
    "stars-far": (150, "b1073b0e935b70315b4526430c10f5b6930d8095180846103e159a6bc54f1b47"),
}
FG_MIN_BRACKET_DISTANCE = 44  # px on the 1024 grid, from a bracket's centre line

# Everything these checks read, relative to a repo root (what the bites tests clone).
TREE = [SVG, TOOLS] + PKGS + [SHEET] + PBXPROJS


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


def _asset_names(root, pkg):
    d = _path(root, pkg + "/Assets")
    return sorted(os.listdir(d)) if os.path.isdir(d) else []


def _tree_files(base):
    """Every file under a directory as {path relative to it: bytes}."""
    found = {}
    for dirpath, _, names in os.walk(base):
        for name in names:
            full = os.path.join(dirpath, name)
            with open(full, "rb") as fh:
                found[os.path.relpath(full, base).replace(os.sep, "/")] = fh.read()
    return found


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


def _asset_by_id(root, pkg, name, ident):
    for el in ET.fromstring(_bytes(root, pkg + "/Assets/" + name)).iter():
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


def _per_copy(root, fn):
    """Run fn(root, pkg) over both copies; every message names the copy it came from."""
    v = []
    for pkg in PKGS:
        v.extend("%s: %s" % (pkg, m) for m in fn(root, pkg))
    return v


# --- path data: this module's own small parser, deliberately not the generator's ---

_PATH_TOKEN = re.compile(r"[A-Za-z]|[-+]?(?:\d+\.?\d*|\.\d+)(?:[eE][-+]?\d+)?")
_ARITY = {"L": 2, "H": 1, "V": 1, "C": 6, "S": 4, "Q": 4, "T": 2, "A": 7}


def _flat(d):
    """Path data as a flat list: command letters as strings, numbers as floats."""
    return [t if t.isalpha() else float(t) for t in _PATH_TOKEN.findall(d)]


def _one_segment_subpaths(master_d):
    """The master's absolute `M a b L c d L e f ...` cut into one subpath per segment, as _flat() would read it."""
    t = _flat(master_d)
    ok = (len(t) >= 6 and len(t) % 3 == 0 and t[0] == "M"
          and all(t[i] == "L" for i in range(3, len(t), 3)))
    if not ok:
        raise ValueError("master bracket is not absolute M x y then L x y segments: %r; extend this parser" % master_d)
    pts = [tuple(t[i + 1:i + 3]) for i in range(0, len(t), 3)]
    out = []
    for a, b in zip(pts, pts[1:]):
        out += ["M", a[0], a[1], "L", b[0], b[1]]
    return out


def _subpath_segments(d):
    """Segment count of each subpath in path data (M starts a subpath; each drawing command adds its segments)."""
    counts, tokens, i = [], _PATH_TOKEN.findall(d), 0
    while i < len(tokens):
        cmd = tokens[i].upper()
        nums = 0
        i += 1
        while i < len(tokens) and not tokens[i].isalpha():
            nums += 1
            i += 1
        if cmd == "M":
            counts.append(0)
        elif counts and cmd in _ARITY:
            counts[-1] += max(1, nums // _ARITY[cmd])
    return counts


def _is_unfilled(el):
    return el.get("fill") == "none" or bool(re.search(r"fill\s*:\s*none", el.get("style", "")))


# --- project files: simple regexes over the pbxproj text ---

def _objects(text, isa):
    """(id, body) of each top-level multi-line object of this isa."""
    for m in re.finditer(r"^\t\t(\w+)[^\n]*= \{\n(.*?)^\t\t\};", text, re.M | re.S):
        if re.search(r"^\t\t\tisa = %s;" % isa, m.group(2), re.M):
            yield m.group(1), m.group(2)


def _id_list(body, key):
    m = re.search(r"^\t\t\t%s = \(\n(.*?)^\t\t\t\);" % key, body, re.M | re.S)
    return re.findall(r"^\t+(\w+)", m.group(1), re.M) if m else []


# ------------------------------------------------------------------ checks

def _parses(root, pkg):
    v = []
    try:
        doc = _json(root, pkg + "/icon.json")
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


def check_package_parses(root):
    return _per_copy(root, _parses)


def _assets(root, pkg):
    """Every image-name is a file in Assets/, every file there is referenced, names are plain."""
    v = []
    try:
        doc = _json(root, pkg + "/icon.json")
    except (OSError, ValueError):
        return ["icon.json is missing or not valid JSON"]
    referenced = {d["image-name"] for d in _walk_dicts(doc) if "image-name" in d}
    present = set(_asset_names(root, pkg))
    for name in sorted(referenced):
        if "/" in name or ".." in name:
            v.append("image-name %r is not a plain file name" % name)
        elif name not in present:
            v.append("image-name %r has no file in Assets/ (ictool would drop the layer silently)" % name)
    for name in sorted(present - referenced):
        v.append("Assets/%s is not referenced by any layer" % name)
    return v


def check_assets(root):
    return _per_copy(root, _assets)


def _no_network(root, pkg):
    v = []
    files = ["icon.json"] + ["Assets/" + n for n in _asset_names(root, pkg)]
    for name in files:
        try:
            text = _text(root, pkg + "/" + name)
        except OSError:
            continue
        for url in re.findall(r"https?://[^\s\"'<>)]+", text):
            if url != SVG_NS:
                v.append("%s references %s" % (name, url))
        for pattern, why in ((r"<image\b", "<image"), (r"@import", "@import"), (r"<text\b", "<text")):
            if re.search(pattern, text):
                v.append("%s contains %s" % (name, why))
        for href in re.findall(r"href\s*=\s*[\"']([^\"']*)[\"']", text):
            if not href.startswith("#"):
                v.append("%s has an href that is not local: %s" % (name, href))
        for ref in re.findall(r"url\(([^)]*)\)", text):
            if not ref.startswith("#"):
                v.append("%s has url(%s) that is not local" % (name, ref))
    return v


def check_no_network(root):
    return _per_copy(root, _no_network)


def _mark_kept(root, pkg):
    v = []
    try:
        bracket = _master_by_id(root, "bracket")
        got = _asset_by_id(root, pkg, "frame.svg", "bracket")
        if got is None:
            v.append("frame.svg has no #bracket")
        else:
            # The shipped path is the master's polyline cut into one-segment subpaths (the chord trap).
            if _flat(got.get("d") or "") != _one_segment_subpaths(bracket.get("d")):
                v.append("frame.svg bracket d %r is not the master's %r split into one-segment subpaths"
                         % (got.get("d"), bracket.get("d")))
            for attr in ("fill", "stroke", "stroke-width", "stroke-linecap", "stroke-linejoin"):
                if got.get(attr) != bracket.get(attr):
                    v.append("frame.svg bracket %s %r differs from the master's %r"
                             % (attr, got.get(attr), bracket.get(attr)))
        for ident, attrs in (("reticle", ("fill", "stroke", "stroke-width")),
                             ("reticle-ring", ("cx", "cy", "r")),
                             ("reticle-ticks", ("d", "stroke-linecap"))):
            want_el, got_el = _master_by_id(root, ident), _asset_by_id(root, pkg, "reticle.svg", ident)
            if got_el is None:
                v.append("reticle.svg has no #%s" % ident)
                continue
            for attr in attrs:
                if got_el.get(attr) != want_el.get(attr):
                    v.append("reticle.svg #%s %s %r differs from the master's %r"
                             % (ident, attr, got_el.get(attr), want_el.get(attr)))
        stops = [s.get("stop-color") for s in _master_by_id(root, "bg").iter("{%s}stop" % SVG_NS)]
        want = ["srgb:%.5f,%.5f,%.5f,1.00000" % tuple(int(c.lstrip("#")[i:i + 2], 16) / 255 for i in (0, 2, 4))
                for c in stops]
        if _json(root, pkg + "/icon.json").get("fill", {}).get("linear-gradient") != want:
            v.append("icon.json background gradient differs from #bg's stops %s" % stops)
    except (OSError, KeyError, ValueError, ET.ParseError) as exc:
        v.append("could not compare the package with the master: %r" % exc)
    return v


def check_mark_kept(root):
    return _per_copy(root, _mark_kept)


def _no_open_polyline(root, pkg):
    v = []
    for name in _asset_names(root, pkg):
        if not name.endswith(".svg"):
            continue
        try:
            tree = ET.fromstring(_bytes(root, pkg + "/Assets/" + name))
        except (OSError, ET.ParseError) as exc:
            v.append("Assets/%s could not be parsed: %r" % (name, exc))
            continue
        for el in tree.iter("{%s}path" % SVG_NS):
            if not _is_unfilled(el):
                continue
            for n in _subpath_segments(el.get("d") or ""):
                if n > 1:
                    v.append("Assets/%s path %r has an unfilled subpath of %d segments: the glass render and "
                             "actool's flattened fallback draw a closing chord artifact across it; split it "
                             "into one-segment subpaths (icon_tools.py _split_polyline)"
                             % (name, el.get("id") or el.get("d"), n))
    return v


def check_no_open_polyline(root):
    return _per_copy(root, _no_open_polyline)


def _groups(root, pkg):
    try:
        n = len(_json(root, pkg + "/icon.json").get("groups", []))
    except (OSError, ValueError):
        return ["icon.json is missing or not valid JSON"]
    return ["icon.json has %d groups; Icon Composer allows %d and actool rejects more" % (n, MAX_GROUPS)] \
        if n > MAX_GROUPS else []


def check_group_limit(root):
    return _per_copy(root, _groups)


def _reticle_plain(root, pkg):
    """The reticle is a ring and four ticks: no centre dot, no halo layer, nothing else in the layer."""
    v = []
    try:
        doc = _json(root, pkg + "/icon.json")
        names = {d["image-name"] for d in _walk_dicts(doc) if "image-name" in d}
        for name in sorted(names):
            if "halo" in name or name.startswith("dot"):
                v.append("icon.json references %s: the reticle has no halo and no centre dot" % name)
        for name in _asset_names(root, pkg):
            if "halo" in name or name.startswith("dot"):
                v.append("Assets/%s exists: the reticle has no halo and no centre dot" % name)
        reticle = ET.fromstring(_bytes(root, pkg + "/Assets/reticle.svg"))
        circles = list(reticle.iter("{%s}circle" % SVG_NS))
        if [c.get("id") for c in circles] != ["reticle-ring"]:
            v.append("reticle.svg has circles %s, want only reticle-ring" % [c.get("id") for c in circles])
        for c in circles:
            if c.get("r") is not None and float(c.get("r")) < 50:
                v.append("reticle.svg has a circle of radius %s: that is a centre dot" % c.get("r"))
    except (OSError, KeyError, ValueError, ET.ParseError) as exc:
        v.append("could not read the reticle: %r" % exc)
    return v


def check_reticle_plain(root):
    return _per_copy(root, _reticle_plain)


def _bracket_centre_lines(root):
    """The four brackets' one-segment centre lines on the 1024 grid, from the master (this module's own parser)."""
    t = _flat(_master_by_id(root, "bracket").get("d"))
    pts = [(t[i + 1], t[i + 2]) for i in range(0, len(t), 3)]
    segs = []
    for _ in range(4):
        segs += list(zip(pts, pts[1:]))
        pts = [(1024 - y, x) for x, y in pts]
    return segs


def _point_segment_distance(p, a, b):
    (ax, ay), (bx, by) = a, b
    t = max(0.0, min(1.0, ((p[0] - ax) * (bx - ax) + (p[1] - ay) * (by - ay)) / ((bx - ax) ** 2 + (by - ay) ** 2)))
    return ((p[0] - ax - t * (bx - ax)) ** 2 + (p[1] - ay - t * (by - ay)) ** 2) ** 0.5


def _stars(root, pkg):
    v = []
    try:
        segs = _bracket_centre_lines(root)
        for name, (count, digest) in STAR_LAYERS.items():
            data = _bytes(root, "%s/Assets/%s.svg" % (pkg, name))
            if hashlib.sha256(data).hexdigest() != digest:
                v.append("%s.svg is not the pinned star layer: a star moved; if deliberate, update STAR_LAYERS" % name)
            circles = list(ET.fromstring(data).iter("{%s}circle" % SVG_NS))
            if len(circles) != count:
                v.append("%s.svg has %d stars, want %d" % (name, len(circles), count))
            if name == "stars-fg":
                for c in circles:
                    p = (float(c.get("cx")), float(c.get("cy")))
                    near = min(_point_segment_distance(p, a, b) for a, b in segs)
                    if near < FG_MIN_BRACKET_DISTANCE:
                        v.append("stars-fg.svg star at %s is %.1f px from a bracket stroke, want at least %d"
                                 % (p, near, FG_MIN_BRACKET_DISTANCE))
    except (OSError, KeyError, ValueError, ET.ParseError) as exc:
        v.append("could not check the stars: %r" % exc)
    return v


def check_stars(root):
    return _per_copy(root, _stars)


def check_stars_are_deterministic(root):
    """Two runs of the generator's star code give the same layers."""
    tools = _load_tools(root)
    master = tools._load(_path(root, SVG))
    for tier in sorted(STAR_LAYERS):
        if tools.make_stars(tier, master) != tools.make_stars(tier, master):
            return ["%s: two runs of make_stars differ" % tier]
    return []


def check_copies_identical(root):
    """The two packages hold the same files with the same bytes."""
    a, b = (_tree_files(_path(root, pkg)) for pkg in PKGS)
    v = []
    for name in sorted(set(a) | set(b)):
        if name not in b:
            v.append("%s has %s, which %s does not" % (PKGS[0], name, PKGS[1]))
        elif name not in a:
            v.append("%s has %s, which %s does not" % (PKGS[1], name, PKGS[0]))
        elif a[name] != b[name]:
            v.append("%s differs between the two copies: re-run %s" % (name, GENERATOR))
    return v


def check_generator_reproduces_package(root):
    """Both committed packages are byte-identical to what `glass-layers` derives from the master."""
    v = []
    tmp = tempfile.mkdtemp()
    try:
        out = os.path.join(tmp, "AppIcon.icon")
        _load_tools(root).make_glass_layers(_path(root, SVG), out)
        want = _tree_files(out)
        for pkg in PKGS:
            have = _tree_files(_path(root, pkg))
            for name in sorted(set(want) | set(have)):
                if name not in have:
                    v.append("%s: %s is derived by the generator but not committed" % (pkg, name))
                elif name not in want:
                    v.append("%s: %s is committed but the generator does not write it" % (pkg, name))
                elif want[name] != have[name]:
                    v.append("%s: %s differs from the generator's output: re-run %s "
                             "(or update GLASS_SPEC if it was tuned in Icon Composer)" % (pkg, name, GENERATOR))
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    return v


# The tvOS target's icon stack (a brand-assets catalog under iOS/NostromoTV), not the Icon Composer package.
TVOS_ICON_NAME = '"App Icon & Top Shelf Image"'


def _wired(root, rel):
    """One project file: AppIcon.icon is a folder reference in the app's group and Resources phase, only."""
    v = []
    try:
        text = _text(root, rel)
    except OSError:
        return ["%s is missing" % rel]
    refs = [(m.group(1), m.group(2)) for m in re.finditer(
        r"^\t\t(\w+) /\*[^\n]*\*/ = \{isa = PBXFileReference;([^\n]*)\};", text, re.M)
        if "path = AppIcon.icon;" in m.group(2)]
    if len(refs) != 1:
        return ["%s has %d PBXFileReference entries with path = AppIcon.icon;, want exactly one" % (rel, len(refs))]
    ref_id, ref_body = refs[0]
    if "lastKnownFileType = folder.iconcomposer.icon;" not in ref_body:
        v.append("%s: AppIcon.icon's PBXFileReference is not lastKnownFileType = folder.iconcomposer.icon; "
                 "(Xcode would treat the package as an opaque folder or a plain file)" % rel)
    build_files = re.findall(r"^\t\t(\w+) /\*[^\n]*\*/ = \{isa = PBXBuildFile; fileRef = %s\b" % ref_id, text, re.M)

    phases = dict(_objects(text, "PBXResourcesBuildPhase"))
    # The tvOS app (`NostromoTV`) has its own tvOS brand-assets icon stack, not this package. The watch app
    # (`NostromoWatch`, embedded in the iOS app) ships this package too: it declares watchOS circles.
    all_apps = [body for _, body in _objects(text, "PBXNativeTarget")
                if 'productType = "com.apple.product-type.application";' in body
                and "name = NostromoTV;" not in body]
    watch = [body for body in all_apps if "name = NostromoWatch;" in body]
    apps = [body for body in all_apps if body not in watch]
    icon_targets = apps + watch
    if len(apps) != 1:
        v.append("%s has %d application targets, want exactly one" % (rel, len(apps)))
    else:
        if len(build_files) != len(icon_targets):
            v.append("%s has %d PBXBuildFile entries for AppIcon.icon, want exactly one per app that ships it (%d)"
                     % (rel, len(build_files), len(icon_targets)))
        wanted = set()
        for target in icon_targets:
            app_phases = [p for p in _id_list(target, "buildPhases") if p in phases]
            wanted.update(app_phases)
            found = [f for p in app_phases for f in _id_list(phases[p], "files") if f in build_files]
            if len(found) != 1:
                v.append("%s: AppIcon.icon is not in the application target's Resources phase exactly once (%s): "
                         "it would not be compiled and the app would have no icon"
                         % (rel, "watch app" if target in watch else "app"))
        for pid, body in sorted(phases.items()):
            if pid not in wanted and any(f in _id_list(body, "files") for f in build_files):
                v.append("%s: AppIcon.icon is also in Resources phase %s, which is not the application "
                         "target's (an extension would bundle the app icon)" % (rel, pid))

    groups = [body for _, body in _objects(text, "PBXGroup") if re.search(r"^\t\t\tpath = Nostromo;", body, re.M)]
    if len(groups) != 1:
        v.append("%s has %d PBXGroup entries with path = Nostromo;, want exactly one" % (rel, len(groups)))
    elif ref_id not in _id_list(groups[0], "children"):
        v.append("%s: AppIcon.icon (%s) is not a child of the Nostromo group" % (rel, ref_id))

    names = [n for n in re.findall(r"ASSETCATALOG_COMPILER_APPICON_NAME = ([^;]+);", text) if n != TVOS_ICON_NAME]
    needed = 2 * max(1, len(icon_targets))
    if len(names) < needed:
        v.append("%s sets ASSETCATALOG_COMPILER_APPICON_NAME %d times, want at least %d (Debug and Release per app)"
                 % (rel, len(names), needed))
    for n in sorted(set(names) - {"AppIcon"}):
        v.append("%s sets ASSETCATALOG_COMPILER_APPICON_NAME = %s, want AppIcon (the package's name)" % (rel, n))
    if "NostromoGlass" in text:
        v.append("%s still mentions NostromoGlass, the experiment's name" % rel)
    return v


def check_wired(root):
    v = []
    for rel in PBXPROJS:
        v.extend(_wired(root, rel))
    for d in APP_DIRS:
        for dirpath, dirnames, _ in os.walk(_path(root, d)):
            for name in dirnames:
                found = os.path.relpath(os.path.join(dirpath, name), root).replace(os.sep, "/")
                if name.endswith(".icon") and found not in PKGS:
                    v.append("%s is an .icon directory other than the two AppIcon.icon packages "
                             "(actool silently picks one)" % found)
    if os.path.exists(_path(root, REMOVED_GLASS_DIR)):
        v.append("%s exists; the experiment's directory was removed when the package shipped" % REMOVED_GLASS_DIR)
    return v


def check_preview(root):
    try:
        size = _png_size(_bytes(root, SHEET))
    except OSError:
        return ["%s is missing" % SHEET]
    if size != SHEET_SIZE:
        return ["%s is %r, the sheet layout implies %r" % (SHEET, size, SHEET_SIZE)]
    return []


ALL_CHECKS = [check_package_parses, check_assets, check_no_network, check_mark_kept, check_no_open_polyline,
              check_group_limit, check_reticle_plain, check_stars, check_stars_are_deterministic,
              check_copies_identical, check_generator_reproduces_package, check_wired, check_preview]


# ------------------------------------------------------------------ tests

class GlassIconTests(unittest.TestCase):
    def test_every_check_passes_on_the_repo(self):
        for check in ALL_CHECKS:
            with self.subTest(check=check.__name__):
                self.assertEqual(check(REPO_ROOT), [])

    def test_the_pinned_sheet_size_is_what_the_generator_lays_out(self):
        self.assertEqual(_load_tools(REPO_ROOT).glass_sheet_layout(), SHEET_SIZE)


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

    def restore(self, rel):
        shutil.copy(_path(REPO_ROOT, rel), _path(self.root, rel))

    def assertBites(self, check, *needles):
        found = check(self.root)
        self.assertTrue(found, "%s passed on a mutated copy" % check.__name__)
        for needle in needles:
            self.assertTrue(any(needle in line for line in found), "%r not in %r" % (needle, found))

    def test_copy_is_clean(self):
        for check in ALL_CHECKS:
            self.assertEqual(check(self.root), [], check.__name__)

    # --- package and asset shape, on each copy ---

    def test_package_parses_bites_on_typo_key(self):
        self.edit(PKGS[0] + "/icon.json", lambda t: t.replace('"specular"', '"specualr"', 1))
        self.assertBites(check_package_parses, PKGS[0], "specualr")

    def test_package_parses_bites_on_bad_appearance(self):
        self.edit(PKGS[1] + "/icon.json", lambda t: t.replace('"tinted"', '"clear"', 1))
        self.assertBites(check_package_parses, PKGS[1], "clear")

    def test_package_parses_bites_on_invalid_json(self):
        self.edit(PKGS[0] + "/icon.json", lambda t: t + "{")
        self.assertBites(check_package_parses, PKGS[0], "not valid JSON")

    def test_assets_bites_on_missing_file(self):
        os.remove(_path(self.root, PKGS[1] + "/Assets/reticle.svg"))
        self.assertBites(check_assets, PKGS[1], "reticle.svg")

    def test_assets_bites_on_unreferenced_file(self):
        shutil.copy(_path(self.root, PKGS[0] + "/Assets/reticle.svg"), _path(self.root, PKGS[0] + "/Assets/extra.svg"))
        self.assertBites(check_assets, PKGS[0], "extra.svg")

    def test_assets_bites_on_path_in_name(self):
        self.edit(PKGS[0] + "/icon.json", lambda t: t.replace('"reticle.svg"', '"../reticle.svg"', 1))
        self.assertBites(check_assets, "plain file name")

    def test_no_network_bites_on_remote_href(self):
        self.edit(PKGS[0] + "/Assets/reticle.svg",
                  lambda t: t.replace("<circle", '<image href="https://example.com/x.png"/><circle', 1))
        self.assertBites(check_no_network, PKGS[0], "https://example.com")

    def test_no_network_bites_on_text(self):
        self.edit(PKGS[1] + "/Assets/reticle.svg", lambda t: t.replace("<circle", "<text>x</text><circle", 1))
        self.assertBites(check_no_network, PKGS[1], "<text")

    def test_no_network_bites_on_external_url_ref(self):
        self.edit(PKGS[1] + "/Assets/reticle.svg",
                  lambda t: t.replace('stroke="#F5B23E"', 'stroke="#F5B23E" filter="url(x.svg#f)"'))
        self.assertBites(check_no_network, PKGS[1], "url(")

    # --- the mark is the master's, on each copy ---

    def test_mark_kept_bites_on_bracket_stroke_width(self):
        self.edit(PKGS[1] + "/Assets/frame.svg", lambda t: t.replace('stroke-width="12"', 'stroke-width="14"'))
        self.assertBites(check_mark_kept, PKGS[1], "stroke-width")

    def test_mark_kept_bites_on_bracket_caps(self):
        self.edit(PKGS[0] + "/Assets/frame.svg",
                  lambda t: t.replace('stroke-linecap="square"', 'stroke-linecap="butt"'))
        self.assertBites(check_mark_kept, PKGS[0], "stroke-linecap")

    def test_mark_kept_bites_on_bracket_joins(self):
        self.edit(PKGS[0] + "/Assets/frame.svg",
                  lambda t: t.replace('stroke-linejoin="miter"', 'stroke-linejoin="round"'))
        self.assertBites(check_mark_kept, PKGS[0], "stroke-linejoin")

    def test_mark_kept_bites_on_bracket_colour(self):
        self.edit(PKGS[1] + "/Assets/frame.svg", lambda t: t.replace('stroke="#34E2C2"', 'stroke="#34E2C3"'))
        self.assertBites(check_mark_kept, PKGS[1], "bracket stroke ")

    def test_mark_kept_bites_on_bracket_geometry(self):
        self.edit(PKGS[0] + "/Assets/frame.svg", lambda t: t.replace("L 366 216", "L 360 216"))
        self.assertBites(check_mark_kept, PKGS[0], "split into one-segment subpaths")

    def test_mark_kept_bites_on_an_unsplit_bracket(self):
        self.edit(PKGS[0] + "/Assets/frame.svg", lambda t: t.replace("M 216 216 L 366 216", "L 366 216"))
        self.assertBites(check_mark_kept, PKGS[0], "split into one-segment subpaths")

    def test_mark_kept_bites_on_reticle_ring_radius(self):
        self.edit(PKGS[1] + "/Assets/reticle.svg", lambda t: t.replace('r="104"', 'r="100"'))
        self.assertBites(check_mark_kept, PKGS[1], "#reticle-ring r")

    def test_mark_kept_bites_on_reticle_ticks(self):
        self.edit(PKGS[0] + "/Assets/reticle.svg", lambda t: t.replace("M 512 362 L 512 446", "M 512 362 L 512 450"))
        self.assertBites(check_mark_kept, PKGS[0], "#reticle-ticks d")

    def test_mark_kept_bites_on_reticle_colour_and_stroke(self):
        self.edit(PKGS[0] + "/Assets/reticle.svg", lambda t: t.replace('stroke="#F5B23E"', 'stroke="#F5B23F"'))
        self.assertBites(check_mark_kept, PKGS[0], "#reticle stroke")
        self.restore(PKGS[0] + "/Assets/reticle.svg")
        self.edit(PKGS[0] + "/Assets/reticle.svg", lambda t: t.replace('stroke-width="9"', 'stroke-width="10"'))
        self.assertBites(check_mark_kept, PKGS[0], "#reticle stroke-width")

    def test_mark_kept_bites_on_gradient(self):
        self.edit(PKGS[0] + "/icon.json", lambda t: t.replace("0.07843", "0.17843"))
        self.assertBites(check_mark_kept, PKGS[0], "gradient")

    def test_mark_kept_expectation_follows_the_master(self):
        """The expected split is computed from the master's bracket, not remembered."""
        self.edit(SVG, lambda t: t.replace("M 216 366 L 216 216 L 366 216", "M 216 368 L 216 216 L 368 216"))
        self.assertBites(check_mark_kept, "split into one-segment subpaths")

    # --- the chord trap ---

    def test_no_open_polyline_bites_on_the_masters_unsplit_bracket(self):
        self.edit(PKGS[0] + "/Assets/frame.svg",
                  lambda t: t.replace("M 216 366 L 216 216 M 216 216 L 366 216", "M 216 366 L 216 216 L 366 216"))
        self.assertBites(check_no_open_polyline, PKGS[0], "frame.svg", "chord artifact")

    def test_no_open_polyline_bites_in_any_asset_of_either_copy(self):
        self.edit(PKGS[1] + "/Assets/reticle.svg",
                  lambda t: t.replace("<circle", '<path d="M 1 1 L 2 2 L 3 1" fill="none" stroke="#fff"/><circle', 1))
        self.assertBites(check_no_open_polyline, PKGS[1], "reticle.svg", "chord artifact")

    def test_no_open_polyline_leaves_filled_paths_alone(self):
        self.edit(PKGS[0] + "/Assets/reticle.svg",
                  lambda t: t.replace("<circle", '<path d="M 1 1 L 2 2 L 3 1" fill="#fff"/><circle', 1))
        self.assertEqual(check_no_open_polyline(self.root), [])

    # --- the copies and the generator ---

    def test_copies_identical_bites_on_an_edited_icon_json(self):
        self.edit(PKGS[0] + "/icon.json", lambda t: t.replace('"opacity": 0.5', '"opacity": 0.6', 1))
        self.assertBites(check_copies_identical, "icon.json differs between the two copies")

    def test_copies_identical_bites_on_an_edited_asset(self):
        self.edit(PKGS[1] + "/Assets/glow.svg", lambda t: t + "<!-- touched -->\n")
        self.assertBites(check_copies_identical, "glow.svg differs between the two copies")

    def test_copies_identical_bites_on_a_file_in_only_one_copy(self):
        shutil.copy(_path(self.root, PKGS[0] + "/Assets/reticle.svg"), _path(self.root, PKGS[0] + "/Assets/extra.svg"))
        self.assertBites(check_copies_identical, "extra.svg")

    def test_generator_bites_on_a_hand_edit_in_either_copy(self):
        for pkg in PKGS:
            with self.subTest(pkg=pkg):
                self.edit(pkg + "/icon.json", lambda t: t.replace('"opacity": 0.5', '"opacity": 0.6', 1))
                self.assertBites(check_generator_reproduces_package, pkg + ": icon.json differs")
                self.restore(pkg + "/icon.json")

    def test_generator_bites_on_master_change(self):
        self.edit(SVG, lambda t: t.replace('stroke-width="12"', 'stroke-width="14"'))
        self.assertBites(check_generator_reproduces_package, PKGS[0] + ": Assets/frame.svg differs",
                         PKGS[1] + ": Assets/frame.svg differs")

    def test_generator_bites_on_an_uncommitted_layer(self):
        os.remove(_path(self.root, PKGS[1] + "/Assets/glow.svg"))
        self.assertBites(check_generator_reproduces_package, PKGS[1],
                         "glow.svg is derived by the generator but not committed")

    # --- groups, reticle, stars ---

    def _add_group(self, pkg):
        def fn(t):
            doc = json.loads(t)
            doc["groups"].append({"layers": [{"image-name": "glow.svg", "glass": False}],
                                  "shadow": {"kind": "none", "opacity": 0}, "specular": False})
            return json.dumps(doc, indent=2, sort_keys=True) + "\n"
        self.edit(pkg + "/icon.json", fn)

    def test_group_limit_bites_on_a_fifth_group(self):
        self._add_group(PKGS[1])
        self.assertBites(check_group_limit, PKGS[1], "5 groups")

    def test_group_limit_passes_on_four(self):
        self.assertEqual(check_group_limit(self.root), [])

    def test_reticle_plain_bites_on_a_centre_dot(self):
        self.edit(PKGS[0] + "/Assets/reticle.svg",
                  lambda t: t.replace("</g>", '<circle id="dot" cx="512" cy="512" r="80"/></g>'))
        self.assertBites(check_reticle_plain, PKGS[0], "circles")

    def test_reticle_plain_bites_on_a_small_ring(self):
        self.edit(PKGS[1] + "/Assets/reticle.svg", lambda t: t.replace('r="104"', 'r="30"'))
        self.assertBites(check_reticle_plain, PKGS[1], "centre dot")

    def test_reticle_plain_bites_on_a_halo_layer(self):
        shutil.copy(_path(self.root, PKGS[0] + "/Assets/glow.svg"), _path(self.root, PKGS[0] + "/Assets/halo.svg"))
        self.assertBites(check_reticle_plain, PKGS[0], "halo.svg")

    def test_stars_bite_on_a_moved_star(self):
        self.edit(PKGS[0] + "/Assets/stars-mid.svg", lambda t: t.replace("<circle", '<circle data-x="1"', 1))
        self.assertBites(check_stars, PKGS[0], "stars-mid.svg is not the pinned star layer")

    def test_stars_bite_on_a_missing_star(self):
        self.edit(PKGS[1] + "/Assets/stars-far.svg", lambda t: re.sub(r"<circle[^>]*/>\s*", "", t, count=1))
        self.assertBites(check_stars, PKGS[1], "stars-far.svg has 149 stars")

    def test_foreground_stars_bite_when_one_sits_on_a_bracket(self):
        self.edit(PKGS[0] + "/Assets/stars-fg.svg",
                  lambda t: re.sub(r'<circle cx="[^"]*" cy="[^"]*"', '<circle cx="216.0" cy="300.0"', t, count=1))
        self.assertBites(check_stars, PKGS[0], "from a bracket stroke")

    def test_stars_are_deterministic_bites_on_a_nondeterministic_generator(self):
        self.edit(TOOLS, lambda t: t.replace("def make_stars(tier, master):\n",
                                             "def make_stars(tier, master):\n    global _n\n    _n = globals().get('_n', 0) + 1\n", 1)
                  .replace("    cfg = STAR_TIERS[tier]\n    rng = _Rng(cfg[\"seed\"])",
                           "    cfg = STAR_TIERS[tier]\n    rng = _Rng(cfg[\"seed\"] + _n)", 1))
        self.assertBites(check_stars_are_deterministic, "two runs")

    # --- wiring ---

    def test_wired_bites_when_dropped_from_the_resources_phase(self):
        for rel in PBXPROJS:
            with self.subTest(project=rel):
                self.edit(rel, lambda t: re.sub(r"^\t+\w+ /\* AppIcon\.icon in Resources \*/,\n", "", t, flags=re.M))
                self.assertBites(check_wired, rel, "Resources phase")
                self.restore(rel)

    def test_wired_bites_when_dropped_from_the_watch_app_only(self):
        line = "\t\t\t\tWA0000000000000000000091 /* AppIcon.icon in Resources */,\n"
        self.edit(IOS_PBXPROJ, lambda t: t.replace(line, ""))
        self.assertBites(check_wired, IOS_PBXPROJ, "watch app")

    def test_wired_bites_when_the_file_type_is_a_plain_folder(self):
        for rel in PBXPROJS:
            with self.subTest(project=rel):
                self.edit(rel, lambda t: t.replace("lastKnownFileType = folder.iconcomposer.icon;",
                                                   "lastKnownFileType = folder;"))
                self.assertBites(check_wired, rel, "folder.iconcomposer.icon")
                self.restore(rel)

    def test_wired_bites_when_also_added_to_the_extensions_resources_phase(self):
        anchor = "\t\t\t\tBT1800000000000000000005 /* PrivacyInfo.xcprivacy in Resources */,\n"
        icon = "\t\t\t\tGI0000000000000000000002 /* AppIcon.icon in Resources */,\n"
        self.edit(IOS_PBXPROJ, lambda t: t.replace(anchor, anchor + icon))
        self.assertBites(check_wired, IOS_PBXPROJ, IOS_EXTENSION_RESOURCES_PHASE, "not the application")

    def test_wired_bites_when_missing_from_the_nostromo_group(self):
        for rel in PBXPROJS:
            with self.subTest(project=rel):
                self.edit(rel, lambda t: re.sub(r"^\t+\w+ /\* AppIcon\.icon \*/,\n", "", t, flags=re.M))
                self.assertBites(check_wired, rel, "Nostromo group")
                self.restore(rel)

    def test_wired_bites_when_the_file_reference_is_gone(self):
        for rel in PBXPROJS:
            with self.subTest(project=rel):
                self.edit(rel, lambda t: re.sub(r"^\t\t\w+ /\* AppIcon\.icon \*/ = \{isa = PBXFileReference;[^\n]*\n",
                                                "", t, flags=re.M))
                self.assertBites(check_wired, rel, "PBXFileReference")
                self.restore(rel)

    def test_wired_bites_on_a_wrong_appicon_name(self):
        self.edit(MAC_PBXPROJ, lambda t: t.replace("ASSETCATALOG_COMPILER_APPICON_NAME = AppIcon;",
                                                   "ASSETCATALOG_COMPILER_APPICON_NAME = NostromoGlass;", 1))
        self.assertBites(check_wired, MAC_PBXPROJ, "want AppIcon")

    def test_wired_bites_on_a_missing_appicon_name(self):
        self.edit(IOS_PBXPROJ, lambda t: t.replace("ASSETCATALOG_COMPILER_APPICON_NAME = AppIcon;", "", 1))
        self.assertBites(check_wired, IOS_PBXPROJ, "at least 4")

    def test_wired_bites_on_the_experiments_name(self):
        self.edit(IOS_PBXPROJ, lambda t: t + "\n/* NostromoGlass.icon */\n")
        self.assertBites(check_wired, "NostromoGlass")

    def test_wired_bites_on_a_stray_icon_directory(self):
        os.makedirs(_path(self.root, "iOS/Nostromo/Other.icon"))
        self.assertBites(check_wired, "iOS/Nostromo/Other.icon", "other than the two AppIcon.icon packages")

    def test_wired_bites_on_the_experiments_directory_coming_back(self):
        os.makedirs(_path(self.root, REMOVED_GLASS_DIR))
        self.assertBites(check_wired, REMOVED_GLASS_DIR)

    # --- the sheet ---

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
