"""Hermetic tests for the latest-model resolver in scripts/tracker/token_bench.py.

The Models endpoint is mocked; nothing touches the network.

Run with: python3 -m unittest discover -s scripts/tracker/tests -v
"""

import importlib.util
import io
import json
import unittest
from pathlib import Path
from unittest import mock

SCRIPT = Path(__file__).resolve().parent.parent / "token_bench.py"
spec = importlib.util.spec_from_file_location("token_bench", SCRIPT)
bench = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bench)


def pages(*ps):
    it = iter(ps)
    return lambda req, timeout=None: io.BytesIO(json.dumps(next(it)).encode())


def m(id_, created):
    return {"id": id_, "created_at": created}


class ResolveLatestTest(unittest.TestCase):
    def test_picks_newest_sonnet_across_pages(self):
        fake = pages(
            {"data": [m("claude-sonnet-4-5", "2025-09-29T00:00:00Z"), m("claude-opus-9", "2030-01-01T00:00:00Z")],
             "has_more": True, "last_id": "x"},
            {"data": [m("claude-sonnet-5-5", "2026-05-01T00:00:00Z")], "has_more": False},
        )
        with mock.patch.object(bench.urllib.request, "urlopen", fake):
            self.assertEqual(bench.resolve_latest("sonnet", "k"), "claude-sonnet-5-5")

    def test_no_match_fails(self):
        fake = pages({"data": [m("claude-opus-9", "2030-01-01T00:00:00Z")], "has_more": False})
        with mock.patch.object(bench.urllib.request, "urlopen", fake):
            with self.assertRaises(RuntimeError):
                bench.resolve_latest("sonnet", "k")

    def test_network_error_fails(self):
        with mock.patch.object(bench.urllib.request, "urlopen", side_effect=OSError("down")):
            with self.assertRaises(RuntimeError):
                bench.resolve_latest("sonnet", "k")


if __name__ == "__main__":
    unittest.main()
