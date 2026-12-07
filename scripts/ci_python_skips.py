#!/usr/bin/env python3
"""Fail when a Python tooling test run skipped anything that is not on the allowlist.

    python3 scripts/ci_python_skips.py --log /tmp/pytests.txt

Used by both Python jobs in `.github/workflows/ci.yml` (`python-tooling-linux` and
`python-tooling-macos`) on their own log. Every dependency the suites need is installed first, so
a skip means a suite quietly stopped checking something. If a skip ever becomes legitimate, add it
to ALLOWED_SKIPS rather than relaxing the check.

The pattern matches how unittest *reports* a skip: the per-test `... skipped 'reason'` suffix and
the `(skipped=N)` summary count, and deliberately not the bare word. Tests such as
`test_blank_lines_are_skipped` exist because skipping a malformed log line is the behaviour under
test, so grepping the word would fail every run.

The three allowed skips compare the vendored Mother contract with a live Mother checkout, which the
runner does not have (see the docstring in tests/mother_contract/test_contract_fixtures.py). They
skip by design; the vendored-copy-versus-manifest tests still run.

Exit 0 when the reported skips are all allowed and their count equals the summary count; exit 1
with an `::error::` line otherwise. Standard library only; Python 3.9+.
"""

import argparse
import re
import sys

ALLOWED_SKIPS = (
    "test_vendored_copy_matches_mothers_origin_main (test_contract_fixtures.UpstreamDriftTests.test_vendored_copy_matches_mothers_origin_main)",
    "test_mothers_contract_check_script_accepts_every_vendored_fixture (test_contract_fixtures.MothersOwnCheckerTests.test_mothers_contract_check_script_accepts_every_vendored_fixture)",
    "test_every_broker_message_conforms_to_mothers_contract_check (test_fake_mother_broker.ContractTest.test_every_broker_message_conforms_to_mothers_contract_check)",
)

_REPORTED_SKIP = re.compile(r"\.\.\. skipped")
_SUMMARY = re.compile(r"\(skipped=([0-9]+)\)")


def is_allowed(line):
    return any(line.startswith(allowed + " ... skipped") for allowed in ALLOWED_SKIPS)


def check(text):
    """Returns (unexpected_lines, n_allowed, n_summary)."""
    reported = [l for l in text.splitlines() if _REPORTED_SKIP.search(l)]
    unexpected = [l for l in reported if not is_allowed(l)]
    n_allowed = len(reported) - len(unexpected)
    n_summary = sum(int(n) for n in _SUMMARY.findall(text))
    return unexpected, n_allowed, n_summary


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--log", required=True)
    args = parser.parse_args(argv)
    with open(args.log, encoding="utf-8", errors="replace") as f:
        text = f.read()
    unexpected, n_allowed, n_summary = check(text)
    if unexpected or n_summary != n_allowed:
        for line in unexpected:
            print(line)
        print("::error::a test was skipped that is not on the allowlist (allowed skips reported: %d, "
              "summary count: %d) — see the note in scripts/ci_python_skips.py" % (n_allowed, n_summary))
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
