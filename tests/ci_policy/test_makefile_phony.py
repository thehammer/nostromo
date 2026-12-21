"""Every name in the Makefile's `.PHONY` lines is a real target (a dropped space merges two into one).

Run with:  python3 -m unittest discover -s tests/ci_policy -p 'test_makefile_phony.py' -v
"""
import re
import unittest
from pathlib import Path

MAKEFILE = (Path(__file__).resolve().parents[2] / "Makefile").read_text()


class MakefilePhony(unittest.TestCase):
    def test_every_phony_name_is_a_defined_target(self):
        targets = set(re.findall(r"^([A-Za-z0-9_.-]+)\s*:(?!=)", MAKEFILE, re.M))
        phony = [n for m in re.findall(r"^\.PHONY:(.*)$", MAKEFILE, re.M) for n in m.split()]
        missing = [n for n in phony if n not in targets]
        self.assertEqual(missing, [], f".PHONY names with no target (a merged typo?): {missing}")


if __name__ == "__main__":
    unittest.main()
