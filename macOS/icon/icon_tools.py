#!/usr/bin/env python3
"""Helpers for build-icon.sh (Python 3 standard library only).

  variants <master.svg> <outdir>     write the variant SVGs derived from the master
  glyph <master.svg> <out.svg>       write the one-colour glyph
  strip-alpha <in.png> <out.png>     8-bit RGBA PNG -> 8-bit RGB (colour type 2)
  preview <out.png> <png>...         side-by-side, 8x nearest neighbour
  manifest <repo> <out.json> <svg> <rsvg-version> <file>...
  glass-layers <master.svg> <pkg.icon>        write the glass package's layers and icon.json
  glass-sheet <out.png> <ictool-export-dir>   compose the appearance sheet from ictool PNGs
  glass-manifest <repo> <out.json> <svg> <ictool-version-json> <design-generation> <file>...

Every output is deterministic: same input bytes, same output bytes.
"""
import copy
import hashlib
import json
import os
import struct
import sys
import xml.etree.ElementTree as ET
import zlib

SVG_NS = "http://www.w3.org/2000/svg"
ET.register_namespace("", SVG_NS)

# Apple's macOS icon grid: 824 x 824 body centred on 1024, radius 185.
MAC_BODY = 824
MAC_SCALE = MAC_BODY / 1024
MAC_INSET = (1024 - MAC_BODY) / 2
MAC_RADIUS = 185
TINY_STROKE = 64  # bracket stroke at 16 and 32 px (master: 46)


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


def _no_glow(root):
    del _by_id(root, "frame").attrib["filter"]
    del _by_id(root, "dot").attrib["filter"]
    _remove(root, "node-halo")


def _mac_grid(root):
    """Shrink the art to the 824 grid; rx is chosen so the drawn radius is 185."""
    _by_id(root, "bg-rect").set("rx", repr(MAC_RADIUS / MAC_SCALE))
    _by_id(root, "bg-rect").set("ry", repr(MAC_RADIUS / MAC_SCALE))
    _by_id(root, "art").set(
        "transform", "translate(%g %g) scale(%.10f)" % (MAC_INSET, MAC_INSET, MAC_SCALE))


def _transparent(root):
    _remove(root, "bg-rect")


def make_variants(master, outdir):
    os.makedirs(outdir, exist_ok=True)
    base = _load(master)

    def out(name, mutate):
        root = copy.deepcopy(base)
        mutate(root)
        _write(root, os.path.join(outdir, name + ".svg"))

    def ios_light(r):
        for a in ("rx", "ry"):
            _by_id(r, "bg-rect").set(a, "0")

    def ios_tinted(r):
        _transparent(r)
        _no_glow(r)
        _remove(r, "dot-ring")
        _by_id(r, "bracket").set("stroke", "#FFFFFF")
        _by_id(r, "dot").set("fill", "#FFFFFF")

    def mac_small(r):
        _mac_grid(r)
        _no_glow(r)

    def mac_tiny(r):
        mac_small(r)
        _by_id(r, "bracket").set("stroke-width", str(TINY_STROKE))

    out("ios-light", ios_light)
    out("ios-dark", _transparent)
    out("ios-tinted", ios_tinted)
    out("mac", _mac_grid)
    out("mac-small", mac_small)  # 64 px: no glow, no halo
    out("mac-tiny", mac_tiny)    # 16, 32 px: no glow, no halo, heavier stroke


def make_glyph(master, out_path):
    src = _load(master)
    bracket = copy.deepcopy(_by_id(src, "bracket"))
    bracket.set("stroke", "currentColor")
    dot = _by_id(src, "dot")
    root = ET.Element(_q("svg"), {"width": "1024", "height": "1024", "viewBox": "0 0 1024 1024"})
    defs = ET.SubElement(root, _q("defs"))
    defs.append(bracket)
    for angle in (0, 90, 180, 270):
        use = ET.SubElement(root, _q("use"), {"href": "#bracket"})
        if angle:
            use.set("transform", "rotate(%d 512 512)" % angle)
    ET.SubElement(root, _q("circle"), {
        "cx": dot.get("cx"), "cy": dot.get("cy"), "r": dot.get("r"), "fill": "currentColor"})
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


def strip_alpha(src, dst):
    """Drop the alpha channel (the iOS light master is fully opaque, so nothing is lost)."""
    w, h, ch, rows = decode_png(open(src, "rb").read())
    if ch == 4:
        for y, r in enumerate(rows):
            assert all(a == 255 for a in r[3::4]), "alpha is not fully opaque in %s" % src
            rows[y] = bytearray(b for i, b in enumerate(r) if i % 4 != 3)
    open(dst, "wb").write(encode_png(w, h, rows))


def make_preview(dst, sources, scale=8, pad=2, bg=(0xE6, 0xE6, 0xE6)):
    """Sources side by side on a light ground, each enlarged `scale`x nearest neighbour."""
    tiles = []
    for s in sources:
        w, h, ch, rows = decode_png(open(s, "rb").read())
        tiles.append((w, h, ch, rows))
    height = (max(t[1] for t in tiles) + 2 * pad) * scale
    width = (sum(t[0] + pad for t in tiles) + pad) * scale
    canvas = [bytearray(bytes(bg) * width) for _ in range(height)]
    x0 = pad * scale
    for w, h, ch, rows in tiles:
        y0 = pad * scale
        for y in range(h):
            line = bytearray()
            for x in range(w):
                px = rows[y][x * ch:(x + 1) * ch]
                a = px[3] if ch == 4 else 255
                rgb = bytes((px[i] * a + bg[i] * (255 - a) + 127) // 255 for i in range(3))
                line += rgb * scale
            for dy in range(scale):
                canvas[y0 + y * scale + dy][x0 * 3:(x0 + w * scale) * 3] = line
        x0 += (w + pad) * scale
    open(dst, "wb").write(encode_png(width, height, canvas))


def sha256(path):
    return hashlib.sha256(open(path, "rb").read()).hexdigest()


def make_manifest(repo, dst, svg, rsvg_version, files):
    doc = {
        "source": os.path.relpath(svg, repo),
        "source_sha256": sha256(svg),
        "rsvg_convert": rsvg_version,
        "outputs": {os.path.relpath(f, repo): sha256(f) for f in sorted(files)},
    }
    with open(dst, "w") as fh:
        json.dump(doc, fh, indent=2, sort_keys=True)
        fh.write("\n")


# ---------------------------------------------------------------- glass icon package
# Every glass value lives here. Keys not proven live by the Step 0 probes (see the PR) are absent.
# Groups and layers are listed front to back. Tune by eye in Icon Composer, then copy back.
GLASS_SPEC = {
    "design_generation": 27,
    "tinted_dot_fill": "srgb:1.00000,1.00000,1.00000,1.00000",
    "groups": [
        {"specular": True, "shadow": {"kind": "layer-color", "opacity": 0.5},
         "layers": [
             {"asset": "dot", "glass": True, "tinted_fill": True},
             {"asset": "dot-ring", "glass": False},
             {"asset": "halo", "glass": False, "hidden_in_tinted": True}]},
        {"specular": True, "translucency": {"enabled": True, "value": 0.4},
         "shadow": {"kind": "neutral", "opacity": 0.5},
         "layers": [{"asset": "frame", "glass": True}]},
    ],
}
GLASS_RENDITIONS = ("Default", "Dark", "ClearLight", "ClearDark", "TintedLight", "TintedDark")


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


def _glass_layer_svgs(master):
    src = _load(master)
    bracket = _by_id(src, "bracket")
    uses = []
    for angle in (0, 90, 180, 270):
        use = ET.Element(_q("use"), {"href": "#bracket"})
        if angle:
            use.set("transform", "rotate(%d 512 512)" % angle)
        uses.append(use)

    def bare(ident):
        el = copy.deepcopy(_by_id(src, ident))
        el.attrib.pop("filter", None)
        return el

    return {
        "frame": _glass_svg(uses, [bracket]),
        "dot": _glass_svg([bare("dot")]),
        "dot-ring": _glass_svg([bare("dot-ring")]),
        "halo": _glass_svg([bare("node-halo")], [_by_id(src, "halo")]),
    }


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
                    {"appearance": "tinted", "value": {"solid": spec["tinted_dot_fill"]}}]
            if l.get("hidden_in_tinted"):
                layer["hidden-specializations"] = [{"appearance": "tinted", "value": True}]
            layers.append(layer)
        group = {"layers": layers, "specular": g["specular"], "shadow": g["shadow"]}
        if "translucency" in g:
            group["translucency"] = g["translucency"]
        groups.append(group)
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
    """(width, height): row 1 six 256 px renditions, row 2 four 8x small sizes, row 3 generation 26."""
    pad, big = 16, 256
    row1 = pad + 6 * (big + pad)
    row2 = 8 * (16 + 32 + 58 + 87) + pad * 5
    return max(row1, row2), pad + (big + pad) + (8 * 87 + pad) + (big + pad)


def make_glass_sheet(dst, exports, bg=(0x80, 0x80, 0x80)):
    """exports: dir holding <Rendition>-256.png, Default-<px>.png and <Rendition>-256-gen26.png."""
    pad, big, scale = 16, 256, 8
    width, height = glass_sheet_layout()
    canvas = [bytearray(bytes(bg) * width) for _ in range(height)]

    def paste(name, x0, y0, zoom):
        w, h, ch, rows = decode_png(open(os.path.join(exports, name), "rb").read())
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
        x += paste("%s-%d.png" % (r, big), x, y0, 1) + pad
    y0 += big + pad
    x = pad
    for px in (16, 32, 58, 87):
        x += paste("Default-%d.png" % px, x, y0, scale) + pad
    y0 += 8 * 87 + pad
    x = pad
    for r in ("Default", "TintedDark"):  # design generation 26: what iOS 26 devices show
        x += paste("%s-%d-gen26.png" % (r, big), x, y0, 1) + pad
    open(dst, "wb").write(encode_png(width, height, canvas))


def make_glass_manifest(repo, dst, svg, ictool_version, generation, files):
    doc = {
        "source": os.path.relpath(svg, repo),
        "source_sha256": sha256(svg),
        "ictool": json.dumps(json.loads(ictool_version), sort_keys=True, separators=(",", ":")),
        "design_generation": int(generation),
        "outputs": {os.path.relpath(f, repo): sha256(f) for f in sorted(files)},
    }
    with open(dst, "w") as fh:
        json.dump(doc, fh, indent=2, sort_keys=True)
        fh.write("\n")


def main(argv):
    cmd, args = argv[1], argv[2:]
    if cmd == "variants":
        make_variants(*args)
    elif cmd == "glyph":
        make_glyph(*args)
    elif cmd == "strip-alpha":
        strip_alpha(*args)
    elif cmd == "preview":
        make_preview(args[0], args[1:])
    elif cmd == "manifest":
        make_manifest(args[0], args[1], args[2], args[3], args[4:])
    elif cmd == "glass-layers":
        make_glass_layers(*args)
    elif cmd == "glass-sheet":
        make_glass_sheet(*args)
    elif cmd == "glass-manifest":
        make_glass_manifest(args[0], args[1], args[2], args[3], args[4], args[5:])
    else:
        sys.exit("unknown command %s" % cmd)


if __name__ == "__main__":
    main(sys.argv)
