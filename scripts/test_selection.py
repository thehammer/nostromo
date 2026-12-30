#!/usr/bin/env python3
"""Advisory Mac test selection: which test classes a coverage map says a pull request touches.

    scripts/test_selection.py find-map --repo OWNER/NAME --output "$GITHUB_OUTPUT"
    scripts/test_selection.py advise --map class-map.json --changes changes.bin --out advice.json \
        --summary "$GITHUB_STEP_SUMMARY" [--pr N --head-sha S --merge-sha S --base-sha S --map-run-id N]
    scripts/test_selection.py map-health --repo OWNER/NAME --max-age-hours 72 --output "$GITHUB_OUTPUT" \
        --summary "$GITHUB_STEP_SUMMARY"

Used by .github/workflows/test-selection-advisory.yml and, for `map-health`,
.github/workflows/test-class-map-watchdog.yml (docs/ci.md, "Test selection (advisory)").
Nothing gates on it: every path exits 0, and any doubt answers "run all" (or "not healthy").

`find-map` picks the newest `mac-test-class-map` artifact published by a schedule or dispatch run
of `Test class map (nightly)` on main of this repository. `advise` reads that map (made by
scripts/test_selection_map.py) and the pull request's `git diff -z --no-renames --name-status`, and
`decide()` answers `select` (the classes whose covered files changed, plus `ALWAYS_RUN`),
`run_all` or `mac_gate_off` (the Mac shards would not run at all). `map-health` says whether the
nightly is enabled and its newest map is recent, from the API alone (it downloads nothing).

Standard library only; Python 3.9+. Runs under `python3 -I`, which drops this directory from
sys.path, so ci_changes.py and mac_shards.py are loaded by file path.
"""

import argparse
import collections
import datetime
import importlib.util
import json
import os
import re
import sys
import urllib.error
import urllib.parse
import urllib.request

API = "https://api.github.com"
SCHEMA = 1
MAP_WORKFLOW = "test-class-map-nightly.yml"
MAP_ARTIFACT = "mac-test-class-map"
# The GitHub workflow states other than `active`; anything else is reported as `unknown`.
INACTIVE_STATES = ("deleted", "disabled_fork", "disabled_inactivity", "disabled_manually")
TRUSTED_EVENTS = frozenset({"schedule", "workflow_dispatch"})
MODES = ("select", "run_all", "mac_gate_off")
MAC_SWIFT_PREFIXES = ("macOS/Nostromo/", "macOS/NostromoTests/")
CLASS_NAME = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")
_STATUS = re.compile(r"^[A-Z]$")
_MARKDOWN = re.compile(r"([\\|<>`*_\[\]])")
MAX_MAP_BYTES = 32 * 1024 * 1024
SELECTED_BY_SHOWN = 10

_HERE = os.path.dirname(os.path.abspath(__file__))


def _load(name):
    spec = importlib.util.spec_from_file_location(name, os.path.join(_HERE, name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


ci_changes = _load("ci_changes")
mac_shards = _load("mac_shards")

GUARD_CLASSES = frozenset(
    "ZRealNostromoGuardShard%dTests" % n for n in range(1, mac_shards.SHARD_COUNT + 1)
)

# Every class declared in a macOS/NostromoTests file that reads a repo file by path (Swift source,
# fixtures): coverage cannot see a file being read as text, so these always run. Includes helper
# classes those files declare (harmless: only names present in the map are selected).
# tests/ci_policy/test_test_selection_decide.py derives the set from the tree with the read scanner
# of test_ci_changes.py and fails when a name is missing here.
_SOURCE_SCANNING_CLASSES = frozenset((
    "ApprovalByDeviceDrawingTestCase", "ApprovalByDevicePlainTextTests", "ApprovalByDeviceTests",
    "ApprovalByDeviceTimeFormatTests", "ApprovalByDeviceTruncationTests", "ApprovalsFakeTransport", "Clock",
    "CommandOffersWireTests", "Daemon", "DescribedInterfaceDecodeTests", "DetailFake",
    "DeviceActWireDecodingTests", "DeviceActivityDaemonEnumTests", "DeviceActivityViewModelTests",
    "DeviceAdminClientTests", "DeviceAdminModelTests", "DeviceAdminQ2SourceTests",
    "DeviceApprovalsActivityWordsTests", "DeviceApprovalsModelTests", "DeviceApprovalsWireTests",
    "DevicePerriModelTests", "DevicePerriSettingsSwitchTests", "DevicePerriWireTests",
    "DeviceSharingStoreTests", "DeviceWindowHygieneTests", "DeviceWireDecodingTests",
    "TvWireDecodingTests",
    "DeviceWireFixtureTests", "DevicesSettingsSwitchTests", "Entry", "EnvAccessChangeWordingTests",
    "EnvAccessPlainTextTests", "EnvAccessReviewFixTests", "EnvAccessSheetFitnessTests",
    "EnvAccessStoreTests", "EnvAccessWireTests", "EnvAccessWordingTests",
    "FV4DelegateStandIn", "FV4Scheduler",
    "FV4StoreWorld", "FV4TerminalStandIn", "Fake", "FakeClock", "FakeScheduler", "FakeStagingTarget",
    "FakeTransport", "FocusActivityWireDecodeTests", "FocusActivityWiringTests", "FocusKeepRunningTests",
    "FocusModePaneTests", "FocusModeSyncTests", "FredArchiveGrantTrackerTests",
    "FredNeedsYouSurfaceTests", "FredSlackAppControlTests",
    "FredSlackBoundedWindowTests", "FredSlackConnectSheetTests", "FredSlackConversationTests",
    "FredSlackFocusGoneKeyTests", "FredSlackMarkReadKeyWindowTests", "FredSlackOpenInSlackAtOpenTimeTests",
    "FredSlackPromptReturnTests", "FredSlackReloadTests", "FredSlackSignOutGateTests",
    "FredSlackSourceScanTests", "FredSlackTabTests", "FredSlackTextMenuTests",
    "FredSlackUnansweredRequestTests", "FredSlackViewTestCase", "FredSlackWireTests",
    "FredSlackWritingToolsTests", "FullScreenMaskGuardTests", "IDLog", "IdCounter", "Job",
    "KeyReportingWindow", "LMRecorder", "MC2CountsChipsTests", "MC2DetailsSheetTests",
    "MC2JobDetailNoChurnTests", "MC2JobRefresherTests", "MC2JobSlimCrewDecodingTests", "MC2LegibilityTests",
    "MC2ProgressOverlayTests", "MC2StatusCountsTests", "MC2StubHost", "MC3BrokerErrorKindTests",
    "MC3JobDetailDecisionTests", "MC4FakeCenter", "MC4MotherNotifyNoteTests", "MC4NeedsYouCoordinatorTests",
    "MC4NeedsYouRoutingTests", "MC4RelaunchBaselineTests", "MC4ResnapshotGuardTests",
    "MF3MotherAnnotationsTests", "MotherBrokerClientTests", "MotherFocusFitnessTests",
    "MotherLimiterStoreTests", "MotherLimiterStripTests", "MotherLimiterWaitTests",
    "MotherQuotaGateControlTests", "MotherQuotaGateDefaultPermitTests", "MotherQuotaGateFitnessTests",
    "MotherQuotaGateRealGestureTests", "MotherQuotaStoreTests", "MotherQuotaStripTests",
    "MotherQuotaStripWiringTests", "PaneContentViewForEachIdentityTests", "PerriAutoWireTests",
    "PerriDecisionsWireTests",
    "PerriFakeTransport", "PerriQueueDataTests", "PerriQueuePaneTests",
    "PersonGateTests", "Probe",
    "QGHarness", "QGKeyProbe", "QGSchedule", "QGWindow", "QSRig", "Recorder", "RecordingPreviewer", "Rig",
    "RunCommandMenuTests", "RunCommandWireTests", "RunMarkerTests", "SRBody", "SRDrawerPane",
    "SRForeignAreaPane",
    "SRPaneHost", "SRRig", "SRSolidView", "SRTerminalSurface", "ScreenshotRedactionTests", "SentLog",
    "SessionQueueWireTests", "SigPipeGuardTests", "SigPipePolicyTests", "SlackFake", "SlackTestClock", "StagingCallLog", "StagingInsertControllerTests",
    "StagingRig", "StagingRigState", "StagingSide", "StandupCopyTextTests", "StandupFrameWiringTests",
    "StandupStoreTests", "StandupWireDecodingTests", "TeriStandupHistoryTests", "TerminalFitnessTests",
    "Timer", "TrackerGateClock", "TrackerGateEditLog", "TrackerGateHarness", "TrackerHostileTextTests",
    "TrackerLargeBoardTests", "TrackerManualClock", "TrackerManualScheduler", "TrackerPaneClockTests",
    "TrackerPaneViewTests", "TrackerRowLayoutTests", "TrackerScrollSafetyTests", "TrackerStoreTests",
    "TrackerTickingClock", "TranscriptLinkAdversarialTests", "TranscriptLinkDisplayAndSweepTests",
    "TranscriptLinkHostGuardTests", "TranscriptLinkPolicyTests", "TranscriptLinkStreamingTests",
    "TranscriptModeChipTests", "TranscriptViewMenuTests", "UplinkSecurityCopyTests",
    "W", "WiringRequester", "WiringScheduler", "WorkQueryTests", "WorkWireDecodingTests",
))

ALWAYS_RUN = GUARD_CLASSES | mac_shards.PINNED_TO_LISTED_SHARDS | _SOURCE_SCANNING_CLASSES

Decision = collections.namedtuple(
    "Decision",
    "mode reasons selected skipped total_classes selected_tests total_tests selected_seconds total_seconds",
)


class MapError(Exception):
    pass


# ---------------------------------------------------------------------------
# Pure decision
# ---------------------------------------------------------------------------

def parse_time(value):
    """A timezone-aware UTC datetime from `2026-12-17T08:30:00Z` (or with an offset)."""
    if not isinstance(value, str):
        raise ValueError("not a timestamp: %r" % (value,))
    parsed = datetime.datetime.fromisoformat(value.replace("Z", "+00:00"))
    if parsed.tzinfo is None:
        raise ValueError("timestamp without a timezone: %r" % value)
    return parsed.astimezone(datetime.timezone.utc)


def _is_int(value):
    return isinstance(value, int) and not isinstance(value, bool)


def _is_number(value):
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def validate_map(class_map):
    """The map's classes as {name: (set of paths, tests, seconds)}; raises MapError."""
    if not isinstance(class_map, dict):
        raise MapError("map unreadable")
    if class_map.get("schema") != SCHEMA:
        raise MapError("map schema unsupported")
    files, classes = class_map.get("files"), class_map.get("classes")
    if not isinstance(files, list) or not all(isinstance(f, str) for f in files):
        raise MapError("map unreadable")
    if not isinstance(classes, dict):
        raise MapError("map unreadable")
    try:
        parse_time(class_map.get("generated_at"))
    except ValueError:
        raise MapError("map unreadable")
    out = {}
    for name, entry in classes.items():
        if not CLASS_NAME.match(name) or not isinstance(entry, dict):
            raise MapError("map unreadable")
        ids, tests, seconds = entry.get("files"), entry.get("tests", 0), entry.get("seconds", 0.0)
        if not isinstance(ids, list) or not all(_is_int(i) and 0 <= i < len(files) for i in ids):
            raise MapError("map unreadable")
        if not _is_int(tests) or not _is_number(seconds):
            raise MapError("map unreadable")
        out[name] = ({files[i] for i in ids}, tests, float(seconds))
    return out


def _decision(mode, reasons, classes, selected):
    selected = sorted(selected)
    chosen = set(selected)
    skipped = sorted(c for c in classes if c not in chosen)
    return Decision(
        mode=mode,
        reasons=list(reasons),
        selected=selected,
        skipped=skipped,
        total_classes=len(classes),
        selected_tests=sum(classes[c][1] for c in selected),
        total_tests=sum(c[1] for c in classes.values()),
        selected_seconds=round(sum(classes[c][2] for c in selected), 3),
        total_seconds=round(sum(c[2] for c in classes.values()), 3),
    )


def _run_all(reasons, classes=None):
    classes = classes or {}
    return _decision("run_all", reasons, classes, classes)


def _is_mac_swift(path):
    return (
        ci_changes._is_plain_repo_path(path)
        and path.endswith(".swift")
        and path.startswith(MAC_SWIFT_PREFIXES)
    )


def decide(changes, class_map, now, max_age_hours=48):
    """Decision for `changes` ([(status, path)]) against `class_map` (parsed JSON or None).

    Pure. Any doubt (no map, stale map, a path the map cannot speak for, an error) is `run_all`."""
    try:
        return _decide(changes, class_map, now, max_age_hours)
    except Exception:  # fail safe: run everything
        return _run_all(["selector error"])


def _decide(changes, class_map, now, max_age_hours):
    if class_map is None:
        return _run_all(["no map"])
    try:
        classes = validate_map(class_map)
    except MapError as err:
        return _run_all([str(err)])
    age_hours = (now - parse_time(class_map["generated_at"])).total_seconds() / 3600.0
    if age_hours > max_age_hours:
        return _run_all(["map stale (%dh)" % int(age_hours)], classes)
    if not changes:
        return _run_all(["no changed files"], classes)
    remaining = [(status, path) for status, path in changes if not ci_changes._mac_skippable(path)]
    if not remaining:
        return _decision("mac_gate_off", ["no changed path reaches the Mac tests"], classes, ())
    for status, path in remaining:
        if status != "M":
            return _run_all(["new or deleted file: %s" % path], classes)
    for _status, path in remaining:
        if not _is_mac_swift(path):
            return _run_all(["not a Mac app or test Swift file: %s" % path], classes)
    mapped = set(class_map["files"])
    for _status, path in remaining:
        if path not in mapped:
            return _run_all(["unmapped: %s" % path], classes)
    changed = {path for _status, path in remaining}
    selected = {name for name, (paths, _t, _s) in classes.items() if paths & changed}
    selected |= ALWAYS_RUN & set(classes)
    return _decision("select", sorted(changed), classes, selected)


def percent(decision):
    if decision.mode == "run_all":
        return 100.0
    if not decision.total_tests:
        return 0.0
    return 100.0 * decision.selected_tests / decision.total_tests


def headline(decision):
    return "Test selection (advisory): would run %d of %d classes (%.1f%% of tests); skipped %d." % (
        len(decision.selected),
        decision.total_classes,
        percent(decision),
        len(decision.skipped),
    )


def escape_markdown(text):
    return _MARKDOWN.sub(r"\\\1", str(text)).replace("\n", " ").replace("\r", " ")


def detail_line(decision):
    if decision.mode == "run_all":
        return "run all: " + "; ".join(escape_markdown(r) for r in decision.reasons)
    if decision.mode == "mac_gate_off":
        return "mac gate off: no changed path reaches the Mac tests"
    shown = decision.reasons[:SELECTED_BY_SHOWN]
    line = "selected by: " + ", ".join(escape_markdown(p) for p in shown)
    if len(decision.reasons) > len(shown):
        line += " (+%d more)" % (len(decision.reasons) - len(shown))
    return line


# ---------------------------------------------------------------------------
# I/O
# ---------------------------------------------------------------------------

def parse_changes(data):
    """[(status, path)] from `git diff -z --no-renames --name-status` output; raises ValueError."""
    tokens = data.decode("utf-8").split("\0")
    if tokens and tokens[-1] == "":
        tokens.pop()
    if len(tokens) % 2:
        raise ValueError("odd number of name-status tokens")
    changes = []
    for status, path in zip(tokens[0::2], tokens[1::2]):
        if not _STATUS.match(status) or not path:
            raise ValueError("not a name-status entry: %r" % status)
        changes.append((status, path))
    return changes


def load_map(path):
    """(parsed map or None, problem or None). A missing file is no map; anything else odd is unreadable."""
    if not path or not os.path.isfile(path):
        return None, None
    try:
        if os.path.getsize(path) > MAX_MAP_BYTES:
            return None, "map unreadable"
        with open(path, encoding="utf-8") as f:
            return json.load(f), None
    except (OSError, ValueError):
        return None, "map unreadable"


def _optional_int(value):
    if value is None or value == "":
        return None
    if not str(value).isdigit():
        raise argparse.ArgumentTypeError("expected a number")
    return int(value)


def _sha(value):
    if value in (None, ""):
        return None
    if not re.match(r"^[0-9a-f]{40}$", value):
        raise argparse.ArgumentTypeError("expected a 40-hex commit sha")
    return value


def _repo(value):
    if not re.match(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$", value):
        raise argparse.ArgumentTypeError("repo must be OWNER/NAME")
    return value


def _now(value):
    return parse_time(value) if value else datetime.datetime.now(datetime.timezone.utc)


def advise(args):
    now = _now(args.now)
    class_map, problem = load_map(args.map)
    try:
        if args.changes and os.path.isfile(args.changes):
            with open(args.changes, "rb") as f:
                changes = parse_changes(f.read())
        else:
            changes = []
    except (OSError, ValueError):
        changes = None
    if getattr(args, "map_lookup", None) == "error":
        decision = _run_all(["selector error"])  # find-map could not ask the API: not the same as no map
    elif problem:
        decision = _run_all([problem])
    elif changes is None:
        decision = _run_all(["selector error"], _classes_or_none(class_map))
    else:
        decision = decide(changes, class_map, now)
    usable = isinstance(class_map, dict) and problem is None
    map_commit = class_map.get("commit") if usable and isinstance(class_map.get("commit"), str) else None
    map_age = None
    if usable:
        try:
            map_age = round((now - parse_time(class_map.get("generated_at"))).total_seconds() / 3600.0, 1)
        except ValueError:
            map_age = None
    advice = {
        "schema": SCHEMA,
        "pr": args.pr,
        "head_sha": args.head_sha,
        "merge_sha": args.merge_sha,
        "base_sha": args.base_sha,
        "map_run_id": args.map_run_id,
        "map_commit": map_commit if map_commit and re.match(r"^[0-9a-f]{7,40}$", map_commit) else None,
        "map_age_hours": map_age,
        "mode": decision.mode,
        "reasons": decision.reasons,
        "selected": decision.selected,
        "skipped": decision.skipped,
        "total_classes": decision.total_classes,
        "selected_tests": decision.selected_tests,
        "total_tests": decision.total_tests,
        "selected_seconds": decision.selected_seconds,
        "total_seconds": decision.total_seconds,
    }
    os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
    with open(args.out, "w", encoding="utf-8") as f:
        json.dump(advice, f, indent=1, sort_keys=True)
        f.write("\n")
    if advice["map_age_hours"] is None:
        map_line = "map: none"
    else:
        map_line = "map: %sh old, commit %s, run %s" % (
            advice["map_age_hours"],
            (advice["map_commit"] or "unknown")[:12],
            advice["map_run_id"] if advice["map_run_id"] is not None else "unknown",
        )
    lines = [headline(decision), detail_line(decision), map_line]
    if args.summary:
        with open(args.summary, "a", encoding="utf-8") as f:
            f.write("\n\n".join(lines) + "\n")
    print("\n".join(lines))
    return 0


def _classes_or_none(class_map):
    try:
        return validate_map(class_map)
    except MapError:
        return None


def build_request(url, token):
    req = urllib.request.Request(url)
    req.add_header("Accept", "application/vnd.github+json")
    req.add_header("Authorization", "Bearer " + token)
    req.add_header("X-GitHub-Api-Version", "2022-11-28")
    return req


class NoAuthRedirectHandler(urllib.request.HTTPRedirectHandler):
    """Follows the API's redirects (artifact and log downloads go to blob storage) without the token."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        new = super().redirect_request(req, fp, code, msg, headers, newurl)
        if new is not None:
            for name in [k for k in new.headers if k.lower() == "authorization"]:
                del new.headers[name]
            for name in [k for k in new.unredirected_hdrs if k.lower() == "authorization"]:
                del new.unredirected_hdrs[name]
        return new


class GitHubApi:
    """`json(path)` and `download(path, max_bytes)` against api.github.com; the token never leaves it."""

    def __init__(self, token):
        self._token = token
        self._opener = urllib.request.build_opener(NoAuthRedirectHandler())
        # Requests left this hour, from the last response that said (None until one does). The limit is
        # shared with every workflow of the repository, so long readers stop well above zero.
        self.rate_remaining = None

    def _read(self, path, max_bytes):
        with self._opener.open(build_request(API + path, self._token), timeout=60) as resp:
            remaining = resp.headers.get("X-RateLimit-Remaining")
            if remaining is not None and str(remaining).strip().isdigit():
                self.rate_remaining = int(str(remaining).strip())
            body = resp.read(max_bytes + 1)
        if len(body) > max_bytes:
            raise ValueError("response over %d bytes" % max_bytes)
        return body

    def json(self, path):
        return json.loads(self._read(path, MAX_MAP_BYTES))

    def download(self, path, max_bytes):
        return self._read(path, max_bytes)


def trusted_main_runs(runs, repo):
    """Runs triggered by schedule or dispatch on main of `repo` itself, newest first."""
    keep = [
        r for r in runs
        if r.get("event") in TRUSTED_EVENTS
        and r.get("head_branch") == "main"
        and (r.get("head_repository") or {}).get("full_name") == repo
        and _is_int(r.get("id"))
    ]
    return sorted(keep, key=lambda r: r["id"], reverse=True)


def live_artifact(api, repo, run_id, name):
    """The run's non-expired artifact called `name`, or None."""
    query = urllib.parse.urlencode({"name": name})
    listing = api.json("/repos/%s/actions/runs/%d/artifacts?%s" % (repo, run_id, query))
    for artifact in listing.get("artifacts") or ():
        if artifact.get("name") == name and artifact.get("expired") is False:
            return artifact
    return None


def find_map_run(api, repo):
    """The newest trusted run with a live map artifact (the API's run object), or None."""
    query = urllib.parse.urlencode({"branch": "main", "status": "completed", "per_page": 50})
    runs = api.json("/repos/%s/actions/workflows/%s/runs?%s" % (repo, MAP_WORKFLOW, query))
    for run in trusted_main_runs(runs.get("workflow_runs") or (), repo):
        if live_artifact(api, repo, run["id"], MAP_ARTIFACT):
            return run
    return None


def find_map(args, api):
    """Writes `run_id=<id or empty>` and `lookup=found|none|error`; always exits 0 (advisory). A 404 (the
    nightly workflow is not on main yet) is `none`; any other failure is `error`, which `advise` reports as
    `run all: selector error` rather than `no map`."""
    run_id, lookup = None, "none"
    try:
        if api is None:
            api = GitHubApi(os.environ["GITHUB_TOKEN"])
        run = find_map_run(api, args.repo)
        if run is not None:
            run_id, lookup = run["id"], "found"
    except urllib.error.HTTPError as err:
        print("find-map: HTTP %s" % err.code, file=sys.stderr)
        lookup = "none" if err.code == 404 else "error"
    except Exception as err:
        print("find-map: %s" % type(err).__name__, file=sys.stderr)
        lookup = "error"
    lines = ["run_id=%s" % (run_id if run_id is not None else ""), "lookup=%s" % lookup]
    with open(args.output, "a", encoding="utf-8") as f:
        f.write("\n".join(lines) + "\n")
    print("\n".join(lines))
    return 0


def _map_health(api, repo, now, max_age_hours):
    """`(healthy, detail)`. `detail` reaches an issue body, so it holds only fixed text and integers."""
    state = api.json("/repos/%s/actions/workflows/%s" % (repo, MAP_WORKFLOW)).get("state")
    if state != "active":
        return False, "workflow not active (%s)" % (state if state in INACTIVE_STATES else "unknown")
    run = find_map_run(api, repo)
    if run is None:
        return False, "no live map artifact"
    age = now - parse_time(run.get("updated_at"))
    described = "run %d, %dh old" % (run["id"], max(0, int(age.total_seconds() // 3600)))
    if age > datetime.timedelta(hours=max_age_hours):
        return False, "map stale: " + described
    return True, described


def map_health(args, api):
    """Writes `healthy=true|false` and `detail=<one line>`; always exits 0. A lookup that fails is not
    healthy: the watchdog would rather open an issue than stay quiet."""
    try:
        if api is None:
            api = GitHubApi(os.environ["GITHUB_TOKEN"])
        healthy, detail = _map_health(api, args.repo, _now(args.now), args.max_age_hours)
    except urllib.error.HTTPError as err:
        healthy, detail = False, "lookup error (HTTP %d)" % err.code
    except Exception as err:
        print("map-health: %s" % type(err).__name__, file=sys.stderr)
        healthy, detail = False, "lookup error"
    lines = ["healthy=%s" % ("true" if healthy else "false"), "detail=%s" % detail]
    with open(args.output, "a", encoding="utf-8") as f:
        f.write("\n".join(lines) + "\n")
    if args.summary:
        try:
            with open(args.summary, "a", encoding="utf-8") as f:
                f.write("Test class map: %s\n\n%s\n" % (lines[0], detail))
        except OSError as err:  # the answer is already in --output
            print("map-health: summary: %s" % type(err).__name__, file=sys.stderr)
    print("\n".join(lines))
    return 0


def _parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = parser.add_subparsers(dest="command", required=True)
    p = sub.add_parser("find-map")
    p.add_argument("--repo", required=True, type=_repo)
    p.add_argument("--output", required=True)
    p = sub.add_parser("map-health")
    p.add_argument("--repo", required=True, type=_repo)
    p.add_argument("--max-age-hours", required=True, type=int)
    p.add_argument("--output", required=True)
    p.add_argument("--summary")
    p.add_argument("--now")
    p = sub.add_parser("advise")
    p.add_argument("--map")
    p.add_argument("--changes")
    p.add_argument("--out", required=True)
    p.add_argument("--summary")
    p.add_argument("--pr")
    p.add_argument("--head-sha")
    p.add_argument("--merge-sha")
    p.add_argument("--base-sha")
    p.add_argument("--map-run-id")
    p.add_argument("--map-lookup")
    p.add_argument("--now")
    return parser.parse_args(argv)


def _clean(args):
    """Advisory: an unexpected argument value is dropped (recorded as null), never fatal."""
    for name, check in (("pr", _optional_int), ("map_run_id", _optional_int),
                        ("head_sha", _sha), ("merge_sha", _sha), ("base_sha", _sha)):
        try:
            setattr(args, name, check(getattr(args, name)))
        except argparse.ArgumentTypeError:
            setattr(args, name, None)
    return args


def main(argv=None, api=None):
    args = _parse_args(argv)
    if args.command == "find-map":
        return find_map(args, api)
    if args.command == "map-health":
        return map_health(args, api)
    try:
        return advise(_clean(args))
    except Exception as err:  # never fail the advisory job
        print("advise: %s" % type(err).__name__, file=sys.stderr)
        line = headline(_run_all(["selector error"]))
        print(line)
        if args.summary:
            try:
                with open(args.summary, "a", encoding="utf-8") as f:
                    f.write(line + "\n\nrun all: selector error\n")
            except OSError:
                pass
        return 0


if __name__ == "__main__":
    sys.exit(main())
