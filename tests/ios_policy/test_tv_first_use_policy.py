"""Source policy: trust-on-first-use is the Apple TV's alone.

Only `Pairing/TvPairing.swift` (the TV pairing flow, which asks for the capture) and
`Transport/TvFirstUsePin.swift` (the capturing delegate) may name `captureFirstUse` or
`TvFirstUsePinDelegate`; `Transport/TvHttpClient.swift` is the one more file that must, because it declares
the pin mode and builds the delegate for it. The phone, the watch and the Mac never take a server's key on
first contact: their keys come from a scanned or typed pairing and are pinned from the start.

Scans run on comment-stripped Swift (a doc comment may mention the names), over every product Swift file
under `iOS/`, `macOS/` and `Shared/*/Sources` (no test targets). Each check is a plain function over text
returning violations (empty == pass), with a "bites" test on synthetic input.

Run with:
    python3 -I -m unittest discover -s tests/ios_policy -v
"""

import os
import re
import unittest

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
KIT = os.path.join(REPO_ROOT, "Shared", "NostromoKit", "Sources", "NostromoKit")

ALLOWED = {
    "Pairing/TvPairing.swift": "starts the TV's pairing with a first-use capture",
    "Transport/TvFirstUsePin.swift": "the capturing delegate",
    "Transport/TvHttpClient.swift": "declares the pin mode and builds the delegate for it",
}
FIRST_USE_RE = re.compile(r"\bcaptureFirstUse\b|\bTvFirstUsePinDelegate\b")
SCAN_ROOTS = [os.path.join(REPO_ROOT, "iOS"), os.path.join(REPO_ROOT, "macOS"),
              os.path.join(REPO_ROOT, "Shared")]


def _strip_comments(source):
    """`source` without `//` and (nested) `/* */` comments, newlines kept. String literals are kept whole.
    (Copied from test_ios_tls_policy.py: each file here runs standalone under `discover -s`.)"""
    out = []
    i, n = 0, len(source)
    while i < n:
        if source.startswith('"""', i):
            end = source.find('"""', i + 3)
            end = n if end < 0 else end + 3
            out.append(source[i:end])
            i = end
        elif source[i] == '"':
            j = i + 1
            while j < n and source[j] not in '"\n':
                j += 2 if source[j] == "\\" else 1
            out.append(source[i:j + 1])
            i = j + 1
        elif source.startswith("//", i):
            end = source.find("\n", i)
            i = n if end < 0 else end
        elif source.startswith("/*", i):
            depth, j = 1, i + 2
            while j < n and depth:
                if source.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif source.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    out.append("\n" if source[j] == "\n" else "")
                    j += 1
            i = j
        else:
            out.append(source[i])
            i += 1
    return "".join(out)


def _rel(path):
    rel = os.path.relpath(path, KIT)
    if rel.startswith(".."):
        rel = os.path.relpath(path, REPO_ROOT)
    return rel.replace(os.sep, "/")


def _product_sources():
    out = []
    for root in SCAN_ROOTS:
        for dirpath, dirs, names in os.walk(root):
            dirs[:] = [d for d in dirs if d not in ("Tests", ".build") and not d.endswith("Tests")]
            for name in names:
                if name.endswith(".swift"):
                    path = os.path.join(dirpath, name)
                    with open(path, "r", encoding="utf-8") as f:
                        out.append((_rel(path), f.read()))
    return out


def first_use_violations(files):
    out = []
    for rel, source in files:
        if rel in ALLOWED:
            continue
        code = _strip_comments(source)
        for m in FIRST_USE_RE.finditer(code):
            out.append(f"{rel}:{code.count(chr(10), 0, m.start()) + 1}: {m.group(0)}")
    return out


class TvFirstUsePolicyTests(unittest.TestCase):
    def test_scan_reads_the_allow_listed_files(self):
        rels = {rel for rel, _ in _product_sources()}
        for allowed in ALLOWED:
            self.assertIn(allowed, rels, f"{allowed} not found: the scan is looking in the wrong place")
        self.assertTrue(any(r.startswith("iOS/") for r in rels))

    def test_only_the_tv_pairing_files_name_first_use_capture(self):
        self.assertEqual(first_use_violations(_product_sources()), [])


class BitesTests(unittest.TestCase):
    def test_bites_on_the_pin_mode_and_the_delegate_outside_the_allow_list(self):
        self.assertTrue(first_use_violations([("iOS/Nostromo/Foo.swift", "pin: .captureFirstUse")]))
        self.assertTrue(first_use_violations([("Transport/WebSocketChannel.swift", "let d = TvFirstUsePinDelegate(host: h)")]))
        self.assertTrue(first_use_violations([("iOS/NostromoWatch/Foo.swift", 'let s = "x"; let m = TvPinMode.captureFirstUse')]))

    def test_passes_in_the_allow_list_and_in_comments(self):
        for rel in ALLOWED:
            self.assertEqual(first_use_violations([(rel, "pin: .captureFirstUse")]), [], rel)
        self.assertEqual(first_use_violations([("iOS/Nostromo/Foo.swift",
                                                "// never .captureFirstUse here\n/* TvFirstUsePinDelegate */\n")]), [])


if __name__ == "__main__":
    unittest.main()
