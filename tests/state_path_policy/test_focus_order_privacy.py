"""The sidebar's focus order is this Mac's preference and nobody else's.

No daemon source (the MCP tool definitions included), NostromoKit wire source or Mac daemon client may
name the store or its UserDefaults key. A Python policy, not a Swift test, so it also runs when only the
daemon changes.
"""

import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
STORE = ROOT / "macOS/Nostromo/UI/FocusListOrganizationStore.swift"
FORBIDDEN = ("FocusListOrganizationStore", "nostromo.sidebar.organization")


def scanned_files():
    daemon = [p for p in (ROOT / "src").rglob("*") if p.is_file()]
    kit = list((ROOT / "Shared/NostromoKit/Sources").rglob("*.swift"))
    mac = [
        p for p in (ROOT / "macOS/Nostromo").rglob("*.swift")
        if p.name.startswith(("NostromodClient", "Daemon"))
    ]
    return daemon, kit, mac


class FocusOrderStaysOnThisMacTests(unittest.TestCase):
    def test_the_scan_sees_what_it_is_meant_to(self):
        daemon, kit, mac = scanned_files()
        self.assertIn(ROOT / "src/mcp/tools/mod.rs", daemon)
        self.assertIn("NostromodClient.swift", [p.name for p in mac])
        self.assertTrue(kit)
        store = STORE.read_text(encoding="utf-8")
        for word in FORBIDDEN:
            self.assertIn(word, store, "control: the scan looks for the right words")

    def test_no_daemon_wire_or_mcp_source_knows_about_the_order(self):
        daemon, kit, mac = scanned_files()
        found = [
            f"{path.relative_to(ROOT)} references {word}"
            for path in daemon + kit + mac
            for word in FORBIDDEN
            if word.encode() in path.read_bytes()
        ]
        self.assertEqual(found, [])


if __name__ == "__main__":
    unittest.main()
