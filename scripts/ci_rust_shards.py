#!/usr/bin/env python3
"""Plan, report and judge the four `Rust tests shard N/4` jobs behind the `Rust tests` check.

    scripts/ci_rust_shards.py plan --shard K --shards 4 --args=SELECTION
    scripts/ci_rust_shards.py report --shard K --mode=M --args=A --partition=P \\
        --log nextest.log --test-outcome=O --out rust-shard-K.json
    scripts/ci_rust_shards.py aggregate --code=C --shards-result=R --reports DIR

SELECTION is what `Select Rust tests` chose (scripts/ci_rust_test_filter.py): cargo target flags, or empty
for the full suite. Every shard computes it from the same merge commit, so all four get the same answer.

`plan` prints `mode`, `partition`, `run` and `doc` for one shard, as `$GITHUB_OUTPUT` lines:
  * `partitioned`: the full suite, a selection with `--lib`, or one of more than `SINGLE_MAX_TEST_BINARIES`
    test binaries. Every shard builds it and runs nextest's `slice:K/4`, which deals the tests of all
    binaries out one by one, so together the slices are the whole list and none is run twice;
  * `single` (shard 1) and `idle` (the others): anything smaller. Shard 1 runs it whole, the others
    install and build nothing.
Doc tests go with shard 1. Bad input prints nothing and exits 1: the shard then runs no test and the
aggregate fails.

`report` boils a shard's nextest log down to a small JSON file. It judges nothing and always exits 0.

`aggregate` is the verdict of the `Rust tests` check. A skipped or missing job counts as passing on GitHub,
so nothing is inferred from silence: exit 0 needs either `--code false` (no Rust-relevant change) with a
shards result of `success` or `skipped`, or ALL of these:
  * the shard jobs' result is `success`, and each of the four shards uploaded one readable report;
  * all reports name the same selection, and their modes are one of the two plans above, with shard K
    holding exactly `slice:K/4`;
  * every shard that ran tests finished: `Test` succeeded, nextest printed its summary, at least one test
    ran, none failed and none was still running;
  * partitioned shards listed the same number of tests. If one had built a different set of binaries, the
    slices would not fit together and tests would be missing from all four.
It prints an `::error::` line for each failed or hung test, and every reason.

Standard library only; Python 3.9+.
"""

import argparse
import glob
import json
import os
import re
import sys

SHARD_COUNT = 4
# A selection of at most this many test binaries is one job's work.
SINGLE_MAX_TEST_BINARIES = 40
# Tests at least this slow are listed in the job summary.
SLOW_SECONDS = 10
SUMMARY_SLOW_TESTS = 30

_WORD = r"(?:--lib|--bins|--test [A-Za-z0-9_]+)"
_SELECTION_RE = re.compile(r"(?:%s(?: %s)*)?" % (_WORD, _WORD))

# nextest colours its output even through `tee` because ci.yml sets CARGO_TERM_COLOR=always.
_ANSI_RE = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
_STARTING_RE = re.compile(r"^ *Starting (\d+) tests? across \d+ binar(?:y|ies)(?: \((?:(\d+) tests?\b)?.*\))?")
_SUMMARY_RE = re.compile(r"^ *Summary \[[^\]]*\] +(\d+)(?:/\d+)? tests? run:")
# `        PASS [   0.004s] ( 1/44) nostromo::graph_client some_test`
_STATUS_RE = re.compile(r"^ *([A-Z][A-Z0-9 +/-]*?) +\[([^\]]*)\] +(?:\([^)]*\) +)?(\S.*?) *$")
_SECONDS_RE = re.compile(r" *(\d+(?:\.\d+)?)s")
# A test that is still going.
_RUNNING = ("SLOW", "TERMINATING")
# LEAK is a test that passed but left a handle open. Any status not named here counts as a failure.
_NOT_FAILED = ("PASS", "LEAK", "SKIP")


def plan(shard, shards, selection):
    """(mode, partition, run, doc) for one shard; ValueError on bad input."""
    if shards != SHARD_COUNT or not 1 <= shard <= shards:
        raise ValueError("shard %d of %d, expected 1 to %d of %d" % (shard, shards, SHARD_COUNT, SHARD_COUNT))
    if not _SELECTION_RE.fullmatch(selection):
        raise ValueError("not a list of cargo target flags: %r" % selection)
    words = selection.split()
    if not words or "--lib" in words or words.count("--test") > SINGLE_MAX_TEST_BINARIES:
        return "partitioned", _slice(shard), True, shard == 1
    if shard == 1:
        return "single", "", True, True
    return "idle", "", False, False


def _slice(shard):
    return "slice:%d/%d" % (shard, SHARD_COUNT)


def parse_log(text):
    """What a nextest log says about the run, as the report's fields."""
    listed = run = None
    failed, finished, running, slow = set(), set(), set(), {}
    for line in _ANSI_RE.sub("", text).splitlines():
        if m := _STARTING_RE.match(line):
            if listed is None:
                listed = int(m.group(1)) + int(m.group(2) or 0)
        elif m := _SUMMARY_RE.match(line):
            run = int(m.group(1))
        elif m := _STATUS_RE.match(line):
            status, time, name = m.groups()
            if status in _RUNNING:
                running.add(name)
                continue
            finished.add(name)
            if status not in _NOT_FAILED:
                failed.add(name)
            seconds = _SECONDS_RE.fullmatch(time)
            if seconds and float(seconds.group(1)) >= SLOW_SECONDS:
                slow[name] = float(seconds.group(1))
    return {
        "listed": listed,
        "run": run,
        "summary_found": run is not None,
        "failed": sorted(failed),
        "hung": sorted(running - finished),
        "slow": [{"name": n, "seconds": s} for n, s in sorted(slow.items(), key=lambda x: (-x[1], x[0]))],
    }


def make_report(shard, mode, selection, partition, log, test_outcome):
    report = {"shard": shard, "mode": mode, "args": selection}
    if mode == "idle":
        return report
    try:
        with open(log, encoding="utf-8", errors="replace") as f:
            text = f.read()
    except OSError as e:
        print("no nextest log: %s" % e, file=sys.stderr)
        text = ""
    report.update(parse_log(text), partition=partition, test_outcome=test_outcome)
    return report


def _is_count(value):
    return type(value) is int  # `True` is an int too


def _names(value):
    return [str(name) for name in value] if isinstance(value, list) else []


def load_reports(directory):
    """({shard: report}, [problems]) from every JSON file under `directory`."""
    reports, problems = {}, []
    for path in sorted(glob.glob(os.path.join(directory, "**", "*.json"), recursive=True)):
        name = os.path.basename(path)
        try:
            with open(path, encoding="utf-8") as f:
                report = json.load(f)
        except (OSError, ValueError) as e:
            problems.append("cannot read report %s: %s" % (name, e))
            continue
        shard = report.get("shard") if isinstance(report, dict) else None
        if not _is_count(shard) or not 1 <= shard <= SHARD_COUNT:
            problems.append("report %s is for no known shard: %r" % (name, shard))
        elif shard in reports:
            problems.append("two reports for shard %d" % shard)
        else:
            reports[shard] = report
    return reports, problems


def _judge_run(shard, report):
    """Problems of one shard that was meant to run tests."""
    problems = []
    if report.get("test_outcome") != "success":
        problems.append("shard %d: `Test` ended %r, expected 'success'" % (shard, report.get("test_outcome")))
    if report.get("summary_found") is not True:
        problems.append("shard %d: nextest printed no summary, so it did not finish" % shard)
    if not _is_count(report.get("run")) or report["run"] < 1:
        problems.append("shard %d ran %r tests, expected at least 1" % (shard, report.get("run")))
    for key in ("failed", "hung"):
        if report.get(key) != []:
            problems.append("shard %d: %s tests: %r" % (shard, key, report.get(key)))
    return problems


def decide(code, shards_result, reports):
    """Every reason the `Rust tests` check must fail; empty when it passes."""
    if code == "false":
        if shards_result in ("success", "skipped"):
            return []
        return ["no Rust-relevant change, but the shard jobs' result is %r" % shards_result]
    problems = []
    if code != "true":
        problems.append("path classifier output is %r, expected 'true' or 'false'" % code)
    if shards_result != "success":
        problems.append("shard jobs' result is %r, expected 'success'" % shards_result)
    shards = range(1, SHARD_COUNT + 1)
    problems += ["shard %d uploaded no report" % k for k in shards if k not in reports]
    present = sorted(reports.items())

    selections = {k: r.get("args") for k, r in present}
    if any(not isinstance(s, str) or s != selections[present[0][0]] for s in selections.values()):
        problems.append("the shards did not select the same tests: %r" % selections)

    # One report that says `partitioned` holds all four to that plan.
    partitioned = any(r.get("mode") == "partitioned" for _, r in present)
    for k, report in present:
        want = "partitioned" if partitioned else ("single" if k == 1 else "idle")
        if report.get("mode") != want:
            problems.append("shard %d mode is %r, expected %r" % (k, report.get("mode"), want))
        if want == "idle" and report.get("mode") == "idle":
            continue
        partition = _slice(k) if partitioned else ""
        if report.get("partition") != partition:
            problems.append("shard %d ran partition %r, expected %r" % (k, report.get("partition"), partition))
        problems += _judge_run(k, report)
    if partitioned:
        listed = {k: r.get("listed") for k, r in present}
        if any(not _is_count(n) or n != listed[present[0][0]] for n in listed.values()):
            problems.append("the shards listed different numbers of tests, so their slices do not fit: %r" % listed)
    return problems


def _error_lines(reports):
    lines = []
    for k, report in sorted(reports.items()):
        lines += ["Rust test failed in shard %d: %s" % (k, name) for name in _names(report.get("failed"))]
        lines += ["Rust test still running when shard %d ended: %s" % (k, name) for name in _names(report.get("hung"))]
    return ["::error::" + " ".join(line.split()) for line in lines]


def _slow_tests(reports):
    """[(seconds, shard, name)], slowest first; entries that are not in the expected shape are left out."""
    found = []
    for k, report in reports.items():
        for test in report.get("slow") if isinstance(report.get("slow"), list) else []:
            if isinstance(test, dict) and isinstance(test.get("seconds"), (int, float)):
                found.append((test["seconds"], k, str(test.get("name"))))
    return sorted(found, reverse=True)


def summary_markdown(code, reports, problems):
    lines = ["## Rust tests: %s" % ("failed" if problems else "passed"), ""]
    if code == "false":
        return "\n".join(lines + ["No Rust-relevant change: no test ran."]) + "\n"
    lines += ["- %s" % problem for problem in problems]
    lines += ["", "| Shard | Mode | Tests run | Tests listed |", "|---|---|---|---|"]
    for k, r in sorted(reports.items()):
        lines.append("| %d | %s | %s | %s |" % (k, r.get("mode"), r.get("run", "-"), r.get("listed", "-")))
    slow = _slow_tests(reports)
    if slow:
        lines += ["", "Tests of %d s or more (%d, slowest %d shown):" % (SLOW_SECONDS, len(slow), SUMMARY_SLOW_TESTS), ""]
        lines += ["| Seconds | Shard | Test |", "|---|---|---|"]
        lines += ["| %.1f | %d | `%s` |" % row for row in slow[:SUMMARY_SLOW_TESTS]]
    return "\n".join(lines) + "\n"


def _run_plan(options):
    try:
        mode, partition, run, doc = plan(options.shard, options.shards, options.args)
    except ValueError as e:
        print("ci_rust_shards plan: %s" % e, file=sys.stderr)
        return 1
    print("mode=%s\npartition=%s\nrun=%s\ndoc=%s" % (mode, partition, str(run).lower(), str(doc).lower()))
    return 0


def _run_report(options):
    report = make_report(
        options.shard, options.mode, options.args, options.partition, options.log, options.test_outcome
    )
    with open(options.out, "w", encoding="utf-8") as f:
        json.dump(report, f, indent=1)
    print(json.dumps(report, indent=1))
    return 0


def _run_aggregate(options):
    reports, problems = load_reports(options.reports) if options.code != "false" else ({}, [])
    problems += decide(options.code, options.shards_result, reports)
    for line in _error_lines(reports):
        print(line)
    for problem in problems:
        print("FAIL: " + problem)
    if not problems:
        ran = sum(r.get("run", 0) for r in reports.values())
        print("ok: %d Rust tests ran and passed" % ran if reports else "ok: no Rust-relevant change, nothing ran")
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a", encoding="utf-8") as f:
            f.write(summary_markdown(options.code, reports, problems))
    return 1 if problems else 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    p = commands.add_parser("plan")
    p.add_argument("--shard", type=int, required=True)
    p.add_argument("--shards", type=int, required=True)
    p.add_argument("--args", required=True)
    p.set_defaults(func=_run_plan)
    p = commands.add_parser("report")
    p.add_argument("--shard", type=int, required=True)
    for name in ("--mode", "--args", "--partition", "--log", "--test-outcome", "--out"):
        p.add_argument(name, required=True)
    p.set_defaults(func=_run_report)
    p = commands.add_parser("aggregate")
    for name in ("--code", "--shards-result", "--reports"):
        p.add_argument(name, required=True)
    p.set_defaults(func=_run_aggregate)
    options = parser.parse_args(argv)
    return options.func(options)


if __name__ == "__main__":
    sys.exit(main())
