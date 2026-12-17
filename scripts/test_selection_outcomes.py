#!/usr/bin/env python3
"""Keep the test-selection ledger: what the advisory selection would have missed.

    scripts/test_selection_outcomes.py --repo OWNER/NAME --days 14 --out ledger.jsonl \
        --summary "$GITHUB_STEP_SUMMARY"

Used by .github/workflows/test-selection-outcomes.yml (docs/ci.md, "Test selection (advisory)").
One ledger row per pull request head, keyed by (pr, head_sha):

1. the previous ledger is the `test-selection-ledger` artifact of the newest successful
   schedule/dispatch run of this workflow on main of this repository (none: start empty);
2. every completed `Test selection (advisory)` run of the last `--days` gives an advice JSON
   (size-capped, schema-checked); a run whose head repository is not this one (a fork) gives an
   untrusted row, reported but never counted;
3. the PR-time outcome is every attempt of the `CI` pull_request runs of that head: the
   `Mac tests shard n/3` jobs that failed have their logs parsed for failing classes; a class whose
   shard passed in a later attempt is flaky;
4. the post-merge outcome, when the pull request merged with this head, is the `CI` push run of
   the merge commit, parsed the same way;
5. a false negative is a failing, non-flaky class that the row did not select (modes `select` and
   `mac_gate_off`), whether or not the map knew the class: one it did not know (a class added since
   the map, or one the map left out) is flagged `unmapped`.

Rows whose CI is still running or missing stay `pending` and are recomputed next time; final rows
are kept as they are; rows older than 60 days are dropped.

API budget (the token's limit is shared with every workflow of the repository): an advisory run
already in the previous ledger is never read again, at most `--max-evaluations` rows are evaluated
per run (oldest first; the rest wait as a backlog), and the run stops reading as soon as the API
reports fewer than `--rate-floor` requests left, writing the partial ledger. Standard library only;
Python 3.9+.
Runs under `python3 -I`, so test_selection.py (the API client and validators) is loaded by path.
"""

import argparse
import datetime
import importlib.util
import io
import json
import os
import re
import statistics
import sys
import urllib.parse
import zipfile

_HERE = os.path.dirname(os.path.abspath(__file__))


def _load(name):
    spec = importlib.util.spec_from_file_location(name, os.path.join(_HERE, name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


ts = _load("test_selection")
NoAuthRedirectHandler = ts.NoAuthRedirectHandler
build_request = ts.build_request

ADVISORY_WORKFLOW = "test-selection-advisory.yml"
ADVICE_ARTIFACT = "test-selection-advice"
ADVICE_MEMBER = "advice.json"
LEDGER_WORKFLOW = "test-selection-outcomes.yml"
LEDGER_ARTIFACT = "test-selection-ledger"
LEDGER_MEMBER = "ledger.jsonl"
CI_WORKFLOW = "ci.yml"
MAX_ADVICE_BYTES = 256 * 1024
# 60 days of rows (~2,000 at ~33 PR heads a day); a select or mac_gate_off row lists every known class
# (selected + skipped, ~23 KB for ~790 classes): ~46 MB at worst.
MAX_LEDGER_BYTES = 64 * 1024 * 1024
MAX_LOG_BYTES = 32 * 1024 * 1024
KEEP_DAYS = 60
MAX_PAGES = 10
MAX_EVALUATIONS = 150
RATE_FLOOR = 300
PER_PAGE = 100
MAC_SHARD_JOB = re.compile(r"^Mac tests shard [1-3]/3$")
FAILED_CASE = re.compile(
    r"Test Case '-\[NostromoTests\.([A-Za-z_][A-Za-z0-9_]*) [A-Za-z_][A-Za-z0-9_]*\]' failed"
)
SHA = re.compile(r"^[0-9a-f]{40}$")
CLASS_NAME = ts.CLASS_NAME
_is_int = ts._is_int


def _names(value):
    if not isinstance(value, list) or not all(isinstance(c, str) and CLASS_NAME.match(c) for c in value):
        raise ValueError("not a list of class names")
    return sorted(set(value))


# ---------------------------------------------------------------------------
# Validation of downloaded data
# ---------------------------------------------------------------------------

def zip_member(data, member, max_bytes):
    """The bytes of `member` in the zip `data`, refusing anything over `max_bytes`."""
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        try:
            info = archive.getinfo(member)
        except KeyError:
            raise ValueError("no %s in the artifact" % member)
        if info.file_size > max_bytes:
            raise ValueError("%s is over %d bytes" % (member, max_bytes))
        with archive.open(info) as f:
            body = f.read(max_bytes + 1)
    if len(body) > max_bytes:
        raise ValueError("%s is over %d bytes" % (member, max_bytes))
    return body


def validate_advice(advice, run_head_sha):
    """The fields a ledger row needs, or ValueError. Strict: ints are ints, names are identifiers."""
    if not isinstance(advice, dict) or advice.get("schema") != ts.SCHEMA:
        raise ValueError("wrong schema")
    pr = advice.get("pr")
    if not _is_int(pr) or pr <= 0:
        raise ValueError("pr is not a positive integer")
    head = advice.get("head_sha")
    if not isinstance(head, str) or not SHA.match(head) or head != run_head_sha:
        raise ValueError("head_sha is not the run's head")
    if advice.get("mode") not in ts.MODES:
        raise ValueError("unknown mode")
    for key in ("total_classes", "selected_tests", "total_tests"):
        if not _is_int(advice.get(key)) or advice[key] < 0:
            raise ValueError("%s is not a count" % key)
    selected, skipped = _names(advice.get("selected")), _names(advice.get("skipped"))
    mode = advice["mode"]
    selected_count = len(selected)
    if mode == "run_all":
        selected = []  # everything runs: no false negative is possible, and the full list is ~23 KB a row
        share = 100.0
    elif advice["total_tests"]:
        share = round(100.0 * advice["selected_tests"] / advice["total_tests"], 1)
    else:
        share = 0.0
    return {
        "pr": pr,
        "head_sha": head,
        "mode": mode,
        "selected_count": selected_count,
        "total_classes": advice["total_classes"],
        "percent": share,
        "selected": selected,
        "skipped": skipped,
    }


ROW_KEYS = (
    "pr", "head_sha", "advisory_run_id", "advisory_created_at", "trusted", "mode", "selected_count",
    "total_classes", "percent", "selected", "skipped", "status", "pr_failures", "post_merge_failures", "flaky",
    "false_negatives",
)


def validate_row(row):
    """A previous ledger row, re-checked like an advice (the artifact is data too)."""
    if not isinstance(row, dict) or set(row) != set(ROW_KEYS):
        raise ValueError("ledger row has the wrong keys")
    if not _is_int(row["pr"]) or row["pr"] <= 0 or not isinstance(row["head_sha"], str) or not SHA.match(row["head_sha"]):
        raise ValueError("ledger row key malformed")
    if row["mode"] not in ts.MODES or row["status"] not in ("final", "pending") or not isinstance(row["trusted"], bool):
        raise ValueError("ledger row mode/status malformed")
    if not _is_int(row["advisory_run_id"]) or not _is_int(row["selected_count"]) or not _is_int(row["total_classes"]):
        raise ValueError("ledger row counts malformed")
    if not isinstance(row["percent"], (int, float)) or isinstance(row["percent"], bool):
        raise ValueError("ledger row percent malformed")
    ts.parse_time(row["advisory_created_at"])
    for key in ("selected", "skipped", "pr_failures", "post_merge_failures", "flaky"):
        row[key] = _names(row[key])
    negatives = row["false_negatives"]
    if not isinstance(negatives, list) or not all(
        isinstance(n, dict) and set(n) == {"class", "when", "unmapped"} and isinstance(n["class"], str)
        and CLASS_NAME.match(n["class"]) and n["when"] in ("pr", "post-merge") and isinstance(n["unmapped"], bool)
        for n in negatives
    ):
        raise ValueError("ledger row false_negatives malformed")
    return row


# ---------------------------------------------------------------------------
# CI outcomes
# ---------------------------------------------------------------------------

def failing_classes(log_text):
    return {m.group(1) for m in FAILED_CASE.finditer(log_text)}


def shard_history(api, repo, run):
    """{shard job name: [(attempt, conclusion, failing classes)]} over every attempt of `run`."""
    history = {}
    attempts = run.get("run_attempt") if _is_int(run.get("run_attempt")) else 1
    for attempt in range(1, max(1, attempts) + 1):
        jobs = api.json("/repos/%s/actions/runs/%d/attempts/%d/jobs?per_page=100" % (repo, run["id"], attempt))
        for job in jobs.get("jobs") or ():
            name = job.get("name")
            if not isinstance(name, str) or not MAC_SHARD_JOB.match(name):
                continue
            classes = set()
            if job.get("conclusion") == "failure" and _is_int(job.get("id")):
                log = api.download("/repos/%s/actions/jobs/%d/logs" % (repo, job["id"]), MAX_LOG_BYTES)
                classes = failing_classes(log.decode("utf-8", errors="replace"))
            history.setdefault(name, []).append((attempt, job.get("conclusion"), classes))
    return history


def classify(history):
    """(failing, flaky): a failure followed by a pass of the same shard in a later attempt is flaky."""
    failing, flaky = set(), set()
    for attempts in history.values():
        attempts = sorted(attempts, key=lambda a: a[0])
        for i, (_attempt, _conclusion, classes) in enumerate(attempts):
            passed_later = any(c == "success" for _a, c, _cl in attempts[i + 1:])
            (flaky if passed_later else failing).update(classes)
    return failing, flaky - failing


def ci_outcome(api, repo, event, sha):
    """(failing, flaky) of the `CI` runs of `event` at `sha`, or None while any is missing or running."""
    query = urllib.parse.urlencode({"event": event, "head_sha": sha, "per_page": 20})
    runs = api.json("/repos/%s/actions/workflows/%s/runs?%s" % (repo, CI_WORKFLOW, query)).get("workflow_runs") or []
    runs = [r for r in runs if r.get("head_sha") == sha and _is_int(r.get("id"))]
    if not runs or any(r.get("status") != "completed" for r in runs):
        return None
    failing, flaky = set(), set()
    for run in runs:
        f, k = classify(shard_history(api, repo, run))
        failing |= f
        flaky |= k
    return failing, flaky - failing


def false_negatives(row, failing, when):
    """Failing classes the row did not select. Not `failing & skipped`: `skipped` holds only classes the map
    knew, so a failing class added since the map (or one it left out) would never count."""
    if row["mode"] == "run_all":
        return []
    selected, known = set(row["selected"]), set(row["selected"]) | set(row["skipped"])
    return [{"class": c, "when": when, "unmapped": c not in known} for c in sorted(set(failing) - selected)]


def evaluate(api, repo, row):
    """`row` with its outcome fields filled in (status, failures, flaky, false negatives)."""
    row = dict(row, status="pending", pr_failures=[], post_merge_failures=[], flaky=[], false_negatives=[])
    pr_time = ci_outcome(api, repo, "pull_request", row["head_sha"])
    if pr_time is None:
        return row
    failing, flaky = pr_time
    final = False
    post_failing = set()
    pull = api.json("/repos/%s/pulls/%d" % (repo, row["pr"]))
    head = (pull.get("head") or {}).get("sha")
    if pull.get("merged") is True and head == row["head_sha"]:
        merge_sha = pull.get("merge_commit_sha")
        post = ci_outcome(api, repo, "push", merge_sha) if isinstance(merge_sha, str) and SHA.match(merge_sha) else None
        if post is not None:
            post_failing, post_flaky = post
            flaky |= post_flaky
            final = True
    elif pull.get("merged") is True or pull.get("state") == "closed" or head != row["head_sha"]:
        final = True  # closed unmerged, or merged / still open with a newer head: this head never lands
    negatives = false_negatives(row, failing, "pr") + false_negatives(row, post_failing, "post-merge")
    row.update(
        status="final" if final else "pending",
        pr_failures=sorted(failing),
        post_merge_failures=sorted(post_failing),
        flaky=sorted(flaky - failing - post_failing),
        false_negatives=negatives,
    )
    return row


# ---------------------------------------------------------------------------
# Artifacts
# ---------------------------------------------------------------------------

def _artifact_bytes(api, repo, run_id, name, member, max_bytes):
    artifact = ts.live_artifact(api, repo, run_id, name)
    if artifact is None or not _is_int(artifact.get("id")):
        return None
    data = api.download("/repos/%s/actions/artifacts/%d/zip" % (repo, artifact["id"]), max_bytes)
    return zip_member(data, member, max_bytes)


def previous_ledger(api, repo):
    """{(pr, head_sha): row} from the newest trusted successful run's ledger artifact (empty if none)."""
    query = urllib.parse.urlencode({"branch": "main", "status": "success", "per_page": 20})
    runs = api.json("/repos/%s/actions/workflows/%s/runs?%s" % (repo, LEDGER_WORKFLOW, query))
    for run in ts.trusted_main_runs(runs.get("workflow_runs") or (), repo):
        body = _artifact_bytes(api, repo, run["id"], LEDGER_ARTIFACT, LEDGER_MEMBER, MAX_LEDGER_BYTES)
        if body is None:
            continue
        rows = {}
        for line in body.decode("utf-8").splitlines():
            if not line.strip():
                continue
            try:
                row = validate_row(json.loads(line))
            except ValueError:
                continue
            rows[(row["pr"], row["head_sha"])] = row
        return rows
    return {}


def advisory_runs(api, repo, since):
    runs = []
    for page in range(1, MAX_PAGES + 1):
        query = urllib.parse.urlencode(
            {"status": "completed", "created": ">=" + since.strftime("%Y-%m-%d"), "per_page": PER_PAGE, "page": page}
        )
        batch = api.json("/repos/%s/actions/workflows/%s/runs?%s" % (repo, ADVISORY_WORKFLOW, query)).get("workflow_runs") or []
        runs.extend(batch)
        if len(batch) < PER_PAGE:
            break
    return [r for r in runs if _is_int(r.get("id"))]


def advice_row(api, repo, run):
    """A new (not yet evaluated) row from one advisory run, or ValueError."""
    head = run.get("head_sha")
    body = _artifact_bytes(api, repo, run["id"], ADVICE_ARTIFACT, ADVICE_MEMBER, MAX_ADVICE_BYTES)
    if body is None:
        raise ValueError("no advice artifact")
    fields = validate_advice(json.loads(body.decode("utf-8")), head)
    created = run.get("created_at")
    ts.parse_time(created)
    return dict(
        fields,
        advisory_run_id=run["id"],
        advisory_created_at=created,
        trusted=(run.get("head_repository") or {}).get("full_name") == repo,
    )


# ---------------------------------------------------------------------------
# Ledger
# ---------------------------------------------------------------------------

OUTCOME_DEFAULTS = (("status", "pending"), ("pr_failures", []), ("post_merge_failures", []), ("flaky", []),
                    ("false_negatives", []))


def _as_pending(row):
    """`row` with any outcome field it lacks (a row not evaluated yet) set to its pending default."""
    return dict({k: v for k, v in OUTCOME_DEFAULTS}, **row)


def update_ledger(api, repo, now, days, max_evaluations=MAX_EVALUATIONS, rate_floor=RATE_FLOOR):
    """(rows sorted by key, notes) after one pass."""
    notes = []
    rows = previous_ledger(api, repo)
    read_runs = {row["advisory_run_id"] for row in rows.values()}

    def rate_low():
        remaining = getattr(api, "rate_remaining", None)
        return remaining is not None and remaining < rate_floor

    stopped = False
    fresh = {}
    for run in sorted(advisory_runs(api, repo, now - datetime.timedelta(days=days)), key=lambda r: r["id"]):
        if run["id"] in read_runs:
            continue  # its advice is in the ledger already: never read twice
        if rate_low():
            stopped = True
            break
        try:
            row = advice_row(api, repo, run)
        except Exception as err:
            notes.append("advisory run %d: advice skipped (%s)" % (run["id"], type(err).__name__))
            continue
        fresh[(row["pr"], row["head_sha"])] = row  # newest run of a head wins
    for key, row in fresh.items():
        old = rows.get(key)
        if old is not None and old["status"] == "final":
            continue
        rows[key] = row
    cutoff = now - datetime.timedelta(days=KEEP_DAYS)
    kept = {key: row for key, row in rows.items() if ts.parse_time(row["advisory_created_at"]) >= cutoff}
    waiting = sorted(
        (key for key, row in kept.items() if row.get("status") != "final"),
        key=lambda key: (ts.parse_time(kept[key]["advisory_created_at"]), key),
    )
    evaluated = 0
    for key in waiting:
        if evaluated >= max_evaluations:
            break
        if rate_low():
            stopped = True
            break
        evaluated += 1
        try:
            kept[key] = evaluate(api, repo, kept[key])
        except Exception as err:
            notes.append("PR %d: outcome not read (%s)" % (kept[key]["pr"], type(err).__name__))
            kept[key] = _as_pending(dict(kept[key], status="pending"))
    if stopped:
        notes.append("stopped early: API rate limit remaining %s below floor %d"
                     % (getattr(api, "rate_remaining", None), rate_floor))
    if len(waiting) > evaluated:
        notes.append("backlog: %d rows not evaluated (cap %d per run)" % (len(waiting) - evaluated, max_evaluations))
    out = {key: {k: _as_pending(row)[k] for k in ROW_KEYS} for key, row in kept.items()}
    return [out[k] for k in sorted(out)], notes


def summary_lines(rows, notes):
    esc = ts.escape_markdown
    trusted = [r for r in rows if r["trusted"]]
    selects = [r for r in trusted if r["mode"] == "select"]
    negatives = [(r["pr"], n["class"], n["when"], n["unmapped"]) for r in trusted for n in r["false_negatives"]]
    failures = sorted({c for r in trusted for c in r["pr_failures"] + r["post_merge_failures"]})
    flaky = sorted({c for r in trusted for c in r["flaky"]})
    lines = [
        "### Test selection outcomes",
        "",
        "- rows: %d (final %d, pending %d, untrusted %d)" % (
            len(rows), sum(r["status"] == "final" for r in rows),
            sum(r["status"] == "pending" for r in rows), len(rows) - len(trusted),
        ),
        "- would have selected: %d rows; median share of tests run: %s" % (
            len(selects), ("%.1f%%" % statistics.median(r["percent"] for r in selects)) if selects else "n/a",
        ),
        "- failing Mac classes seen: %d" % len(failures),
        "- false negatives: %d" % len(negatives),
    ]
    if negatives:
        lines += ["", "| PR | class | when | in map |", "| --- | --- | --- | --- |"]
        lines += ["| #%d | %s | %s | %s |" % (pr, esc(cls), when, "no" if unmapped else "yes")
                  for pr, cls, when, unmapped in sorted(negatives)]
    if flaky:
        lines += ["", "- flaky classes: " + ", ".join(esc(c) for c in flaky)]
    if notes:
        lines += ["", "- notes: " + "; ".join(esc(n) for n in notes)]
    return lines


def _now(value):
    return ts.parse_time(value) if value else datetime.datetime.now(datetime.timezone.utc)


def _parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--repo", required=True, type=ts._repo)
    parser.add_argument("--days", type=int, default=14)
    parser.add_argument("--out", required=True)
    parser.add_argument("--summary")
    parser.add_argument("--now")
    parser.add_argument("--max-evaluations", type=int, default=MAX_EVALUATIONS,
                        help="rows evaluated per run at most (default %(default)s); the rest wait")
    parser.add_argument("--rate-floor", type=int, default=RATE_FLOOR,
                        help="stop reading when the API reports fewer requests left (default %(default)s)")
    return parser.parse_args(argv)


def main(argv=None, api=None):
    args = _parse_args(argv)
    try:
        if api is None:
            api = ts.GitHubApi(os.environ["GITHUB_TOKEN"])
        rows, notes = update_ledger(api, args.repo, _now(args.now), args.days, args.max_evaluations, args.rate_floor)
    except Exception as err:
        print("test-selection-outcomes: %s: %s" % (type(err).__name__, err), file=sys.stderr)
        return 1
    os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
    with open(args.out, "w", encoding="utf-8") as f:
        for row in rows:
            f.write(json.dumps(row, sort_keys=True) + "\n")
    for row in rows:
        if row["trusted"]:
            for n in row["false_negatives"]:
                print("::warning::test selection would have skipped failing class %s on PR #%d (%s)%s"
                      % (n["class"], row["pr"], n["when"], " (not in the map)" if n["unmapped"] else ""))
    lines = summary_lines(rows, notes)
    if args.summary:
        with open(args.summary, "a", encoding="utf-8") as f:
            f.write("\n".join(lines) + "\n")
    print("\n".join(lines))
    return 0


if __name__ == "__main__":
    sys.exit(main())
