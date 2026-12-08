#!/usr/bin/env python3
"""Helpers for build-icon.sh (Python 3 standard library only).

  variants <master.svg> <outdir>     write the variant SVGs derived from the master
  glyph <master.svg> <out.svg>       write the one-colour glyph
  strip-alpha <in.png> <out.png>     8-bit RGBA PNG -> 8-bit RGB (colour type 2)
  preview <out.png> <png>...         side-by-side, 8x nearest neighbour
  manifest <repo> <out.json> <svg> <rsvg-version> <file>...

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


def decode_png(data):
    """8-bit, non-interlaced colour type 2 or 6 -> (width, height, channels, rows)."""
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
    assert depth == 8 and ctype in (2, 6) and interlace == 0, "unsupported PNG %r" % (ihdr,)
    ch = 3 if ctype == 2 else 4
    stride = w * ch
    raw = zlib.decompress(idat)
    rows, prev = [], bytearray(stride)
    for y in range(h):
        off = y * (stride + 1)
        ft = raw[off]
        cur = bytearray(raw[off + 1:off + 1 + stride])
        if ft == 1:
            for i in range(ch, stride):
                cur[i] = (cur[i] + cur[i - ch]) & 255
        elif ft == 2:
            for i in range(stride):
                cur[i] = (cur[i] + prev[i]) & 255
        elif ft == 3:
            for i in range(stride):
                left = cur[i - ch] if i >= ch else 0
                cur[i] = (cur[i] + ((left + prev[i]) >> 1)) & 255
        elif ft == 4:
            for i in range(stride):
                a = cur[i - ch] if i >= ch else 0
                b = prev[i]
                c = prev[i - ch] if i >= ch else 0
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                pred = a if pa <= pb and pa <= pc else (b if pb <= pc else c)
                cur[i] = (cur[i] + pred) & 255
        elif ft != 0:
            raise ValueError("bad PNG filter %d" % ft)
        rows.append(cur)
        prev = cur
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
    else:
        sys.exit("unknown command %s" % cmd)


if __name__ == "__main__":
    main(sys.argv)
