"""Policy: no `TimelineView` is placed inside a `List { ... }` in the iOS view tree.

A `TimelineView` inside a `List` is a row of its own, so when its content is empty it still draws a blank
rounded card (the empty "Waiting on you" card at the top of the Queue tab). The clock goes outside the List,
wrapping it, and the section takes `now` and emits nothing while it is empty.

Run with: python3 -m unittest discover -s tests/ios_policy -v
"""

import glob
import os
import re
import unittest

REPO_ROOT = os.path.join(os.path.dirname(__file__), "..", "..")
VIEWS = os.path.join(REPO_ROOT, "iOS", "Nostromo")


def strip_comments(source):
    source = re.sub(r"/\*.*?\*/", "", source, flags=re.S)
    return re.sub(r"(?<!:)//[^\n]*", "", source)


def timeline_views_inside_lists(source):
    """Count `TimelineView(` occurrences inside the braces of any `List {` / `List(...) {`."""
    code = strip_comments(source)
    hits = 0
    for m in re.finditer(r"\bList\s*(\([^)]*\))?\s*\{", code):
        depth, i = 1, m.end()
        while i < len(code) and depth:
            depth += {"{": 1, "}": -1}.get(code[i], 0)
            i += 1
        hits += len(re.findall(r"\bTimelineView\s*\(", code[m.end():i]))
    return hits


class TimelineViewInListPolicy(unittest.TestCase):
    def test_no_timeline_view_inside_a_list(self):
        bad = []
        for path in glob.glob(os.path.join(VIEWS, "**", "*.swift"), recursive=True):
            with open(path, encoding="utf-8") as f:
                if timeline_views_inside_lists(f.read()):
                    bad.append(os.path.relpath(path, REPO_ROOT))
        self.assertEqual(bad, [], f"TimelineView inside a List draws a blank row when empty: {bad}")

    def test_waiting_section_owns_no_timeline_view(self):
        with open(os.path.join(VIEWS, "Views", "WaitingOnYouSection.swift"), encoding="utf-8") as f:
            self.assertNotIn("TimelineView", strip_comments(f.read()))

    def test_the_scan_bites(self):
        broken = "List {\n    TimelineView(.periodic(from: .now, by: 30)) { _ in\n        Section { Text(\"x\") }\n    }\n}"
        self.assertEqual(timeline_views_inside_lists(broken), 1)
        fine = "TimelineView(.periodic(from: .now, by: 30)) { c in\n    List { Section { Text(\"x\") } }\n}"
        self.assertEqual(timeline_views_inside_lists(fine), 0)


if __name__ == "__main__":
    unittest.main()
