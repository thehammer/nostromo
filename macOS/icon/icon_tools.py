#!/usr/bin/env python3
"""Helpers for build-icon.sh (Python 3 standard library only).

  glyph <master.svg> <out.svg>                 write the one-colour glyph
  glass-layers <master.svg> <pkg.icon>         write the AppIcon.icon package's layers and icon.json
  fallback-check <build-dir>                   check actool's output (plists, assetutil JSON, mark probe)
  glass-sheet <out.png> <build-dir>            compose the review sheet from ictool PNGs and the fallbacks
  manifest <repo> <out.json> <svg> <ictool-version-json> <actool-version-json> <generation> <file>...

Every output is deterministic: same input bytes, same output bytes.
"""
import copy
import hashlib
import json
import math
import os
import plistlib
import struct
import sys
import xml.etree.ElementTree as ET
import zlib

SVG_NS = "http://www.w3.org/2000/svg"
ET.register_namespace("", SVG_NS)

def _q(tag):
    return "{%s}%s" % (SVG_NS, tag)


def _by_id(root, ident):
    for el in root.iter():
        if el.get("id") == ident:
            return el
    raise KeyError(ident)


def _remove(root, ident):
    el = _by_id(root, ident)
    for parent in root.iter():
        if el in list(parent):
            parent.remove(el)
            return
    raise KeyError(ident)


def _load(path):
    return ET.parse(path).getroot()


def _write(root, path):
    ET.indent(root, space="  ")
    ET.ElementTree(root).write(path, encoding="utf-8", xml_declaration=True)


def make_glyph(master, out_path):
    """One-colour glyph: the thin brackets and the reticle in currentColor. No stars, no nebula."""
    src = _load(master)
    bracket = copy.deepcopy(_by_id(src, "bracket"))
    bracket.set("stroke", "currentColor")
    reticle = copy.deepcopy(_by_id(src, "reticle"))
    reticle.set("stroke", "currentColor")
    root = ET.Element(_q("svg"), {"width": "1024", "height": "1024", "viewBox": "0 0 1024 1024"})
    defs = ET.SubElement(root, _q("defs"))
    defs.append(bracket)
    for angle in (0, 90, 180, 270):
        use = ET.SubElement(root, _q("use"), {"href": "#bracket"})
        if angle:
            use.set("transform", "rotate(%d 512 512)" % angle)
    root.append(reticle)
    _write(root, out_path)


# ---------------------------------------------------------------- PNG

def _chunk(tag, data):
    body = tag + data
    return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)


def _unfilter(raw, h, stride, bpp):
    """Undo PNG scanline filters; bpp is bytes per pixel."""
    rows, prev = [], bytearray(stride)
    for y in range(h):
        off = y * (stride + 1)
        ft = raw[off]
        cur = bytearray(raw[off + 1:off + 1 + stride])
        if ft == 1:
            for i in range(bpp, stride):
                cur[i] = (cur[i] + cur[i - bpp]) & 255
        elif ft == 2:
            for i in range(stride):
                cur[i] = (cur[i] + prev[i]) & 255
        elif ft == 3:
            for i in range(stride):
                left = cur[i - bpp] if i >= bpp else 0
                cur[i] = (cur[i] + ((left + prev[i]) >> 1)) & 255
        elif ft == 4:
            for i in range(stride):
                a = cur[i - bpp] if i >= bpp else 0
                b = prev[i]
                c = prev[i - bpp] if i >= bpp else 0
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                pred = a if pa <= pb and pa <= pc else (b if pb <= pc else c)
                cur[i] = (cur[i] + pred) & 255
        elif ft != 0:
            raise ValueError("bad PNG filter %d" % ft)
        rows.append(cur)
        prev = cur
    return rows


def decode_png(data):
    """8- or 16-bit (high byte kept), non-interlaced colour type 2 or 6 -> (width, height, channels, rows)."""
    assert data[:8] == b"\x89PNG\r\n\x1a\n", "not a PNG"
    pos, idat, ihdr = 8, b"", None
    while pos < len(data):
        n, tag = struct.unpack(">I4s", data[pos:pos + 8])
        body = data[pos + 8:pos + 8 + n]
        if tag == b"IHDR":
            ihdr = struct.unpack(">IIBBBBB", body)
        elif tag == b"IDAT":
            idat += body
        pos += 12 + n
    w, h, depth, ctype, _, _, interlace = ihdr
    assert depth in (8, 16) and ctype in (2, 6) and interlace == 0, "unsupported PNG %r" % (ihdr,)
    ch = 3 if ctype == 2 else 4
    bpp = ch * (depth // 8)
    rows = _unfilter(zlib.decompress(idat), h, w * bpp, bpp)
    if depth == 16:  # keep each sample's high byte
        rows = [bytearray(r[0::2]) for r in rows]
    return w, h, ch, rows


def encode_png(w, h, rows, ctype=2):
    raw = b"".join(b"\x00" + bytes(r) for r in rows)
    return (b"\x89PNG\r\n\x1a\n"
            + _chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, ctype, 0, 0, 0))
            + _chunk(b"IDAT", zlib.compress(raw, 9))
            + _chunk(b"IEND", b""))


def sha256(path):
    return hashlib.sha256(open(path, "rb").read()).hexdigest()


# ---------------------------------------------------------------- glass icon package
# Every glass value lives here. Keys not proven live by the Step 0 probes (see the PR) are absent.
# Groups and layers are listed front to back. Tune by eye in Icon Composer, then copy back.
# FOUR groups is Icon Composer's hard limit (actool: "Too many visible groups").
STAR_GROUP = {"specular": False, "shadow": {"kind": "none", "opacity": 0}}
GLASS_SPEC = {
    "design_generation": 27,
    "tinted_reticle_fill": "srgb:1.00000,1.00000,1.00000,1.00000",
    "groups": [
        {"specular": True, "shadow": {"kind": "neutral", "opacity": 0.5},
         "layers": [
             {"asset": "stars-fg", "glass": False},
             {"asset": "reticle", "glass": True, "tinted_fill": True},
             {"asset": "frame", "glass": True}]},
        dict(STAR_GROUP, layers=[{"asset": "stars-near", "glass": False}]),
        dict(STAR_GROUP, layers=[{"asset": "stars-mid", "glass": False}]),
        dict(STAR_GROUP, layers=[{"asset": "stars-far", "glass": False}, {"asset": "glow", "glass": False}]),
    ],
}
GLASS_RENDITIONS = ("Default", "Dark", "ClearLight", "ClearDark", "TintedLight", "TintedDark")

# The starfield. Positions come from _Rng, a fixed integer algorithm (not Python's `random`, whose
# sequence is not promised across versions), so the layers are byte-stable everywhere. `clear` is the
# radius around the centre kept free for the reticle. `keep` caps the count after filtering;
# `off_brackets` drops stars closer than that many px to a bracket stroke (the foreground stars sit in
# front of the mark).
STAR_COLOURS = ("#FFFFFF", "#FFFFFF", "#DCEBFF", "#CFF7EE", "#FFF1D0")
STAR_TIERS = {
    "stars-fg":   {"seed": 41, "count": 40, "sizes": (9, 12), "lo": 0.8, "hi": 1.0, "keep": 7, "off_brackets": 44},
    "stars-near": {"seed": 33, "count": 18, "sizes": (6, 9, 9, 12), "lo": 0.75, "hi": 1.0},
    "stars-mid":  {"seed": 32, "count": 60, "sizes": (3, 4, 4, 6), "lo": 0.4, "hi": 0.8},
    "stars-far":  {"seed": 31, "count": 150, "sizes": (2, 2, 3), "lo": 0.22, "hi": 0.5},
}
STAR_CLEAR = 150
NEBULA_DISCS = (  # (id, colour, centre x, centre y, radius, centre opacity, mid opacity)
    ("a", "#2FD9BC", 340, 300, 320, 0.24, 0.08),
    ("b", "#7C5CFF", 690, 720, 320, 0.26, 0.09),
)


class _Rng:
    """splitmix64: a few integer operations, identical on every platform and Python version."""

    def __init__(self, seed):
        self.state = seed & 0xFFFFFFFFFFFFFFFF

    def next_int(self):
        self.state = (self.state + 0x9E3779B97F4A7C15) & 0xFFFFFFFFFFFFFFFF
        z = self.state
        z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & 0xFFFFFFFFFFFFFFFF
        z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & 0xFFFFFFFFFFFFFFFF
        return z ^ (z >> 31)

    def uniform(self, lo, hi):
        return lo + (hi - lo) * ((self.next_int() >> 11) / float(1 << 53))

    def choice(self, items):
        return items[self.next_int() % len(items)]


def _segment_distance(p, a, b):
    ax, ay = a
    bx, by = b
    t = max(0.0, min(1.0, ((p[0] - ax) * (bx - ax) + (p[1] - ay) * (by - ay)) / ((bx - ax) ** 2 + (by - ay) ** 2)))
    return math.hypot(p[0] - (ax + t * (bx - ax)), p[1] - (ay + t * (by - ay)))


def _bracket_segments(master):
    """The four brackets' one-segment centre lines, rotated about (512,512), from the master's #bracket."""
    pts = _bracket_points(_by_id(master, "bracket").get("d"))
    segs = []
    for _ in range(4):
        segs += list(zip(pts, pts[1:]))
        pts = [(1024 - y, x) for x, y in pts]  # exact quarter turn about (512,512), clockwise on screen
    return segs


def make_stars(tier, master):
    """[(x, y, size, opacity, colour)] for one STAR_TIERS entry. Deterministic."""
    cfg = STAR_TIERS[tier]
    rng = _Rng(cfg["seed"])
    segs = _bracket_segments(master) if cfg.get("off_brackets") else []
    stars, tries = [], 0
    while len(stars) < cfg["count"] and tries < 20000:
        tries += 1
        x, y = rng.uniform(40, 984), rng.uniform(40, 984)
        if math.hypot(x - 512, y - 512) < STAR_CLEAR:
            continue
        size = rng.choice(cfg["sizes"])
        opacity = rng.uniform(cfg["lo"], cfg["hi"]) if size < 6 else rng.uniform(0.7, 1.0)
        stars.append((x, y, size, opacity, rng.choice(STAR_COLOURS)))
    if segs:
        # Filter after the draw, so the sequence (and so every kept star) does not depend on the margin.
        stars = [s for s in stars if all(_segment_distance(s[:2], a, b) > cfg["off_brackets"] for a, b in segs)]
    return stars[:cfg.get("keep", len(stars))]


def _stars_svg(stars):
    root = _glass_svg([])
    for x, y, size, opacity, colour in stars:
        ET.SubElement(root, _q("circle"), {"cx": "%.1f" % x, "cy": "%.1f" % y, "r": "%.2f" % (size / 2),
                                          "fill": colour, "fill-opacity": "%.2f" % opacity})
        if size >= 9:  # the large ones get a faint four-point sparkle
            r = size * 1.6
            ET.SubElement(root, _q("path"), {
                "d": "M %.1f %.1f L %.1f %.1f M %.1f %.1f L %.1f %.1f" % (x - r, y, x + r, y, x, y - r, x, y + r),
                "stroke": colour, "stroke-opacity": "0.45", "stroke-width": "1.6", "stroke-linecap": "round"})
    return root


def _glow_svg():
    """Two soft discs. Each gradient reaches alpha 0 at its own disc's edge and both discs sit inside the
    canvas, so the layer has no visible edge wherever an app places or clips it."""
    defs, discs = [], []
    for ident, colour, cx, cy, r, centre, mid in NEBULA_DISCS:
        grad = ET.Element(_q("radialGradient"), {"id": ident})
        for offset, op in ((0, centre), (0.55, mid), (1, 0)):
            ET.SubElement(grad, _q("stop"), {"offset": str(offset), "stop-color": colour, "stop-opacity": str(op)})
        defs.append(grad)
        discs.append(ET.Element(_q("circle"), {"cx": str(cx), "cy": str(cy), "r": str(r), "fill": "url(#%s)" % ident}))
    return _glass_svg(discs, defs)


def _glass_svg(children, defs=()):
    root = ET.Element(_q("svg"), {"width": "1024", "height": "1024", "viewBox": "0 0 1024 1024"})
    if defs:
        d = ET.SubElement(root, _q("defs"))
        for el in defs:
            d.append(copy.deepcopy(el))
    for el in children:
        root.append(el)
    return root


def _srgb(hexcolor):
    h = hexcolor.lstrip("#")
    r, g, b = (int(h[i:i + 2], 16) / 255 for i in (0, 2, 4))
    return "srgb:%.5f,%.5f,%.5f,1.00000" % (r, g, b)


def _bracket_points(d):
    """The points of an absolute `M a b L c d L e f` path (the only form accepted)."""
    tokens = d.split()
    if (len(tokens) < 6 or len(tokens) % 3 != 0 or tokens[0] != "M"
            or any(tokens[i] != "L" for i in range(3, len(tokens), 3))):
        raise ValueError("bracket path is not an absolute M x y followed by L x y segments: %r" % d)
    return [(float(tokens[i + 1]), float(tokens[i + 2])) for i in range(0, len(tokens), 3)]


def _split_polyline(d):
    """`M a b L c d L e f` -> `M a b L c d M c d L e f` (one segment per subpath).

    Why: an open multi-segment subpath gets a visible closing chord (the line from its last point back to
    its first) in the generation-26 glass render and in actool's flattened iOS/macOS fallback. One-segment
    subpaths have a zero-area chord. With square caps, two caps at the vertex fill the same corner square
    as one miter join at 90 degrees, so generation 27 is pixel-identical. Only absolute M then L is accepted.
    """
    tokens = d.split()
    _bracket_points(d)  # validates the form
    pts = [(tokens[i + 1], tokens[i + 2]) for i in range(0, len(tokens), 3)]
    return " ".join("M %s %s L %s %s" % (a + b) for a, b in zip(pts, pts[1:]))


def _glass_layer_svgs(master):
    src = _load(master)
    bracket = copy.deepcopy(_by_id(src, "bracket"))
    bracket.set("d", _split_polyline(bracket.get("d")))
    uses = []
    for angle in (0, 90, 180, 270):
        use = ET.Element(_q("use"), {"href": "#bracket"})
        if angle:
            use.set("transform", "rotate(%d 512 512)" % angle)
        uses.append(use)
    layers = {
        "frame": _glass_svg(uses, [bracket]),
        "reticle": _glass_svg([copy.deepcopy(_by_id(src, "reticle"))]),
        "glow": _glow_svg(),
    }
    for tier in STAR_TIERS:
        layers[tier] = _stars_svg(make_stars(tier, src))
    return layers


def _glass_icon_json(master, spec):
    src = _load(master)
    stops = [s.get("stop-color") for s in _by_id(src, "bg").iter(_q("stop"))]
    groups = []
    for g in spec["groups"]:
        layers = []
        for l in g["layers"]:
            layer = {"image-name": l["asset"] + ".svg", "glass": l["glass"]}
            if l.get("tinted_fill"):
                layer["fill-specializations"] = [
                    {"appearance": "tinted", "value": {"solid": spec["tinted_reticle_fill"]}}]
            layers.append(layer)
        groups.append({"layers": layers, "specular": g["specular"], "shadow": g["shadow"]})
    return {
        # No "orientation": it did not change a render in Step 0; the default is top to bottom.
        "fill": {"linear-gradient": [_srgb(c) for c in stops]},
        "groups": groups,
        "supported-platforms": {"circles": ["watchOS"], "squares": "shared"},
    }


def make_glass_layers(master, pkg, spec=None):
    spec = spec or GLASS_SPEC
    assets = os.path.join(pkg, "Assets")
    os.makedirs(assets, exist_ok=True)
    for name, root in _glass_layer_svgs(master).items():
        _write(root, os.path.join(assets, name + ".svg"))
    with open(os.path.join(pkg, "icon.json"), "w") as fh:
        json.dump(_glass_icon_json(master, spec), fh, indent=2, sort_keys=True)
        fh.write("\n")


def glass_sheet_layout():
    """(width, height): row 1 six 256 px renditions, row 2 four 8x small sizes, row 3 generation 26,
    row 4 the real fallbacks (Mac 16 and 32 px at 8x, iOS 120 px at 2x)."""
    pad, big = 16, 256
    row1 = pad + 6 * (big + pad)
    row2 = 8 * (16 + 32 + 58 + 87) + pad * 5
    return max(row1, row2), pad + (big + pad) + (8 * 87 + pad) + (big + pad) + (8 * 32 + pad)


def make_glass_sheet(dst, build, bg=(0x80, 0x80, 0x80)):
    """build: dir holding exports/<Rendition>-256.png, exports/Default-<px>.png,
    exports/<Rendition>-256-gen26.png, fallback-mac.iconset/ and actool-ios/AppIcon60x60@2x.png."""
    pad, big, scale = 16, 256, 8
    exports = os.path.join(build, "exports")
    width, height = glass_sheet_layout()
    canvas = [bytearray(bytes(bg) * width) for _ in range(height)]

    def paste(path, x0, y0, zoom):
        w, h, ch, rows = decode_png(open(path, "rb").read())
        for y in range(h):
            line = bytearray()
            for x in range(w):
                px = rows[y][x * ch:(x + 1) * ch]
                a = px[3] if ch == 4 else 255
                line += bytes((px[i] * a + bg[i] * (255 - a) + 127) // 255 for i in range(3)) * zoom
            for dy in range(zoom):
                canvas[y0 + y * zoom + dy][x0 * 3:(x0 + w * zoom) * 3] = line
        return w * zoom

    y0 = pad
    x = pad
    for r in GLASS_RENDITIONS:
        x += paste(os.path.join(exports, "%s-%d.png" % (r, big)), x, y0, 1) + pad
    y0 += big + pad
    x = pad
    for px in (16, 32, 58, 87):
        x += paste(os.path.join(exports, "Default-%d.png" % px), x, y0, scale) + pad
    y0 += 8 * 87 + pad
    x = pad
    for r in ("Default", "TintedDark"):  # design generation 26: what iOS 26 devices show
        x += paste(os.path.join(exports, "%s-%d-gen26.png" % (r, big)), x, y0, 1) + pad
    y0 += big + pad
    x = pad
    mac = os.path.join(build, "fallback-mac.iconset")
    x += paste(os.path.join(mac, "icon_16x16.png"), x, y0, scale) + pad
    x += paste(os.path.join(mac, "icon_16x16@2x.png"), x, y0, scale) + pad
    x += paste(os.path.join(build, "actool-ios", "AppIcon60x60@2x.png"), x, y0, 2) + pad
    open(dst, "wb").write(encode_png(width, height, canvas))


# ---------------------------------------------------------------- compile check
# Percent of pixels, after compositing alpha over black. The floors below record the design as shipped (thin
# 12-unit brackets and a 9-unit reticle) at each size, a little under the measured figure: the check fails if a
# size gets WORSE than its floor, or if the mark is lost at a size where it is visible today. The previous
# design required 2.0 teal / 0.8 amber everywhere; these thin strokes cannot reach that in the flattened images.
# Entry: (path inside the build dir, min teal %, min amber %). Measured: iOS 120 px 1.2/0.5, iPad 152 px
# 1.6/0.7, Mac 128 px 0.8/0.3, Mac 256 px 1.1/0.5.
FALLBACK_FLOORS = (
    ("actool-ios/AppIcon60x60@2x.png", 1.0, 0.4),
    ("actool-ios/AppIcon76x76@2x~ipad.png", 1.4, 0.6),
    ("fallback-mac.iconset/icon_128x128.png", 0.6, 0.2),
    ("fallback-mac.iconset/icon_128x128@2x.png", 0.9, 0.4),
)
# Known lost in the flattened fallback (shown only on macOS 14/15 and iOS 17/18): a 12-unit stroke on the
# 1024 grid is under one pixel at these sizes. Reported, not checked. Current macOS draws these sizes from the
# layered icon, not from these images.
FALLBACK_KNOWN_LOST = (
    ("fallback-mac.iconset/icon_16x16.png", "Mac 16 px: 12/1024*16 is 0.19 px, the mark is gone (measured 0.0/0.0)"),
    ("fallback-mac.iconset/icon_16x16@2x.png", "Mac 32 px: the strokes are about a third of a pixel (measured 0.3/0.0)"),
)


def mark_figures(png_path):
    """(teal %, amber %) of the pixels, with alpha composited over black."""
    w, h, ch, rows = decode_png(open(png_path, "rb").read())
    teal = amber = 0
    for row in rows:
        for x in range(w):
            r, g, b = row[x * ch], row[x * ch + 1], row[x * ch + 2]
            if ch == 4:
                a = row[x * ch + 3]
                r, g, b = (r * a + 127) // 255, (g * a + 127) // 255, (b * a + 127) // 255
            if g >= 90 and g - r >= 40 and b - r >= 20:
                teal += 1
            elif r >= 150 and r - b >= 60 and g >= 80:
                amber += 1
    n = w * h
    return 100.0 * teal / n, 100.0 * amber / n


def fallback_check(build):
    """Check actool's iOS and Mac output under `build`; returns one string per problem."""
    p = []
    ios, mac = os.path.join(build, "actool-ios"), os.path.join(build, "actool-mac")

    def plist(path):
        with open(path, "rb") as fh:
            return plistlib.load(fh)

    def cars(name):
        with open(os.path.join(build, name)) as fh:
            return json.load(fh)

    # partial plists
    ip = plist(os.path.join(build, "actool-ios.plist"))
    for key, files in (("CFBundleIcons", ["AppIcon60x60"]), ("CFBundleIcons~ipad", ["AppIcon60x60", "AppIcon76x76"])):
        prim = ip.get(key, {}).get("CFBundlePrimaryIcon", {})
        if prim.get("CFBundleIconName") != "AppIcon":
            p.append("iOS plist %s: CFBundleIconName is %r, want 'AppIcon'" % (key, prim.get("CFBundleIconName")))
        if prim.get("CFBundleIconFiles") != files:
            p.append("iOS plist %s: CFBundleIconFiles is %r, want %r" % (key, prim.get("CFBundleIconFiles"), files))
    mp = plist(os.path.join(build, "actool-mac.plist"))
    if mp.get("CFBundleIconFile") != "AppIcon" or mp.get("CFBundleIconName") != "AppIcon":
        p.append("Mac plist: CFBundleIconFile/CFBundleIconName are %r/%r, want AppIcon/AppIcon"
                 % (mp.get("CFBundleIconFile"), mp.get("CFBundleIconName")))

    # assetutil JSON, iOS
    car = cars("actool-ios-car.json")
    big = [e for e in car if e.get("AssetType") == "Icon Image" and e.get("Name") == "AppIcon"
           and e.get("PixelWidth") == 1024 and e.get("PixelHeight") == 1024]
    for idiom in ("phone", "pad"):
        for appearance in ("", "UIAppearanceDark", "ISAppearanceTintable"):
            if not any(e.get("Idiom") == idiom and e.get("Appearance", "") == appearance for e in big):
                p.append("iOS Assets.car: no 1024 AppIcon rendition for idiom %s, appearance %r" % (idiom, appearance or "any"))
    for e in big:
        if e.get("Opaque") is not True:
            p.append("iOS Assets.car: 1024 AppIcon rendition %s (%s, %s) is not opaque"
                     % (e.get("RenditionName"), e.get("Idiom"), e.get("Appearance", "any")))
    if not any(e.get("AssetType") == "IconImageStack" and e.get("Name") == "AppIcon" for e in car):
        p.append("iOS Assets.car: no IconImageStack named AppIcon")
    if not any(e.get("Name") == "AccentColor" for e in car):
        p.append("iOS Assets.car: AccentColor is missing")
    for name, c in (("iOS", car), ("Mac", cars("actool-mac-car.json"))):
        for e in c:
            if e.get("RenditionName", "").startswith("icon_"):
                p.append("%s Assets.car: classic-set rendition %s leaked in" % (name, e["RenditionName"]))
    mcar = cars("actool-mac-car.json")
    if not any(e.get("AssetType") == "IconImageStack" and e.get("Name") == "AppIcon" for e in mcar):
        p.append("Mac Assets.car: no IconImageStack named AppIcon")
    if not any(e.get("AssetType") == "Icon Image" and e.get("Name") == "AppIcon" for e in mcar):
        p.append("Mac Assets.car: no Icon Image rendition for AppIcon")

    # mark probe
    for rel, min_teal, min_amber in FALLBACK_FLOORS:
        path = os.path.join(build, rel)
        if not os.path.exists(path):
            p.append("missing fallback image %s" % rel)
            continue
        teal, amber = mark_figures(path)
        print("%-40s teal %5.2f%% (floor %.1f)  amber %4.2f%% (floor %.1f)" % (rel, teal, min_teal, amber, min_amber))
        if teal < min_teal or amber < min_amber:
            p.append("%s lost the mark: teal %.2f%% (min %.1f), amber %.2f%% (min %.1f)"
                     % (rel, teal, min_teal, amber, min_amber))
    for rel, reason in FALLBACK_KNOWN_LOST:
        path = os.path.join(build, rel)
        if not os.path.exists(path):
            p.append("missing fallback image %s" % rel)
            continue
        teal, amber = mark_figures(path)
        print("%-40s teal %5.2f%%  amber %4.2f%%  KNOWN LOST: %s" % (rel, teal, amber, reason))
    return p


def make_manifest(repo, dst, svg, ictool_version, actool_version, generation, files):
    actool = json.loads(actool_version)["com.apple.actool.version"]
    doc = {
        "source": os.path.relpath(svg, repo),
        "source_sha256": sha256(svg),
        "ictool": json.dumps(json.loads(ictool_version), sort_keys=True, separators=(",", ":")),
        "actool": json.dumps({k: actool[k] for k in ("short-bundle-version", "bundle-version")},
                             sort_keys=True, separators=(",", ":")),
        "design_generation": int(generation),
        "outputs": {os.path.relpath(f, repo): sha256(f) for f in sorted(files)},
    }
    with open(dst, "w") as fh:
        json.dump(doc, fh, indent=2, sort_keys=True)
        fh.write("\n")


def main(argv):
    cmd, args = argv[1], argv[2:]
    if cmd == "glyph":
        make_glyph(*args)
    elif cmd == "glass-layers":
        make_glass_layers(*args)
    elif cmd == "glass-sheet":
        make_glass_sheet(*args)
    elif cmd == "fallback-check":
        problems = fallback_check(*args)
        for p in problems:
            print("error: " + p, file=sys.stderr)
        if problems:
            sys.exit(1)
    elif cmd == "manifest":
        make_manifest(args[0], args[1], args[2], args[3], args[4], args[5], args[6:])
    else:
        sys.exit("unknown command %s" % cmd)


if __name__ == "__main__":
    main(sys.argv)
