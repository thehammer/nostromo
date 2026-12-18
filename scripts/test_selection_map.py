#!/usr/bin/env python3
"""Build the nightly Mac test class map: which repo source files each test class executes.

    scripts/test_selection_map.py shard --shard N --profraw-dir D --build-dir macOS/build \
        --log macOS/build/mac-test-full.log --repo-root . --out shard-N.json [--jobs K]
    scripts/test_selection_map.py merge --in DIR --out class-map.json --commit SHA --run-id N \
        --tests-passed RESULT --repo-root . [--summary PATH]

Used by .github/workflows/test-class-map-nightly.yml (docs/ci.md, "Test selection (advisory)").

`shard` runs on a macOS runner after `make mac-test` with coverage on: `CoverageRecorder` (in
macOS/NostromoTests) left one `<Class>.profraw` per test class. Each one is indexed with
`xcrun llvm-profdata merge -sparse` and summarised with `xcrun llvm-cov export -summary-only`
against the test bundle's binary (NostromoKit is a static library linked into it); files with
any covered line or region are kept, repo-relative, and everything outside the repo or under the
build directory (SwiftPM checkouts, DerivedData) is dropped. Profiles are deleted as they are
processed (disk). Test counts and seconds per class come from the shard's test log.

`merge` joins the three shard maps into the published schema-1 map and refuses (exit 1, no output
file) when the result cannot be trusted: a shard missing or malformed, a class in two shards, no
covered file under macOS/Nostromo/ or under Shared/NostromoKit/Sources/ (instrumentation or package
coverage missing), under 90% of the classes the logs ran mapped, or an oversized map.

Standard library only; Python 3.9+. Runs under `python3 -I`, so mac_shards.py is loaded by path.
"""

import argparse
import concurrent.futures
import datetime
import glob
import importlib.util
import json
import os
import re
import subprocess
import sys

SCHEMA = 1
SHARDS = (1, 2, 3)
MIN_MAPPED_SHARE = 0.9
MAX_MAP_BYTES = 20 * 1024 * 1024
TAIL = "_tail"
CLASS_NAME = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")
APP_PREFIX = "macOS/Nostromo/"
KIT_PREFIX = "Shared/NostromoKit/Sources/"
_SHARED_SOURCE = re.compile(r"^Shared/[^/]+/Sources/.+\.swift$")
_TEST_CASE = re.compile(r"Test Case '-\[NostromoTests\.(\w+) \w+\]' (passed|failed|skipped)")
_SUITE = re.compile(r"Test Suite '(\w+)' (?:passed|failed) at ")
# A Mach-O image built with coverage carries this section name in its load commands.
_COVMAP = b"__llvm_covmap"
_HEADER_BYTES = 1024 * 1024

_HERE = os.path.dirname(os.path.abspath(__file__))


def _load(name):
    spec = importlib.util.spec_from_file_location(name, os.path.join(_HERE, name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


mac_shards = _load("mac_shards")


class MapError(Exception):
    pass


def _say(message):
    print("test-selection-map: %s" % message, file=sys.stderr)


# ---------------------------------------------------------------------------
# Log parsing
# ---------------------------------------------------------------------------

def parse_class_test_counts(log_text):
    """{class: number of test cases that passed, failed or were skipped}."""
    counts = {}
    for m in _TEST_CASE.finditer(log_text):
        counts[m.group(1)] = counts.get(m.group(1), 0) + 1
    return counts


def parse_ran_classes(log_text):
    """Every class the log shows running: a finished class suite or a finished test case."""
    ran = {m.group(1) for m in _SUITE.finditer(log_text) if m.group(1) not in ("All", "Selected")}
    ran.update(parse_class_test_counts(log_text))
    return ran


# ---------------------------------------------------------------------------
# shard
# ---------------------------------------------------------------------------

def _run_subprocess(cmd):
    return subprocess.run(cmd, check=True, stdout=subprocess.PIPE, universal_newlines=True).stdout


def find_test_binary(build_dir):
    pattern = os.path.join(build_dir, "Build", "Products", "*", "NostromoTests.xctest", "Contents", "MacOS", "NostromoTests")
    matches = sorted(glob.glob(pattern))
    if not matches:
        raise MapError("no NostromoTests binary under %s" % build_dir)
    return matches[0]


def _is_instrumented(path):
    try:
        with open(path, "rb") as f:
            return _COVMAP in f.read(_HEADER_BYTES)
    except OSError:
        return False


def other_instrumented_images(binary):
    """Dynamic frameworks and dylibs next to the test bundle that carry coverage (normally none)."""
    products = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(binary))))
    candidates = glob.glob(os.path.join(products, "*.framework", "Versions", "A", "*"))
    candidates += glob.glob(os.path.join(products, "*.dylib"))
    out = []
    for path in sorted(candidates):
        if os.path.isfile(path) and not os.path.islink(path) and _is_instrumented(path):
            out.append(path)
    return out


def _within(path, root):
    return path == root or path.startswith(root + os.sep)


def covered_repo_files(export, repo_root, build_dir):
    """Sorted repo-relative paths with any covered line or region in an `llvm-cov export` JSON."""
    root = os.path.realpath(repo_root)
    build = os.path.realpath(build_dir)
    out = set()
    for data in export.get("data") or ():
        for entry in data.get("files") or ():
            summary = entry.get("summary") or {}
            lines = (summary.get("lines") or {}).get("covered") or 0
            regions = (summary.get("regions") or {}).get("covered") or 0
            if lines <= 0 and regions <= 0:
                continue
            name = entry.get("filename")
            if not isinstance(name, str) or not os.path.isabs(name):
                continue
            path = os.path.realpath(name)
            if not _within(path, root) or _within(path, build):
                continue
            out.add(os.path.relpath(path, root).replace(os.sep, "/"))
    return sorted(out)


def _remove(path):
    try:
        os.remove(path)
    except FileNotFoundError:
        pass


def profile_classes(profraw_dir):
    """{class: profraw path}, skipping the tail profile and any name that is not an identifier."""
    out = {}
    for name in sorted(os.listdir(profraw_dir)):
        if not name.endswith(".profraw"):
            continue
        stem = name[: -len(".profraw")]
        if stem == TAIL:
            continue
        if not CLASS_NAME.match(stem):
            _say("skipped a profile whose name is not a class name: %r" % stem)
            continue
        out[stem] = os.path.join(profraw_dir, name)
    return out


def _class_files(run, cls, profraw, binary, objects, repo_root, build_dir):
    profdata = profraw[: -len(".profraw")] + ".profdata"
    try:
        run(["xcrun", "llvm-profdata", "merge", "-sparse", profraw, "-o", profdata])
        cmd = ["xcrun", "llvm-cov", "export", "-summary-only", "-instr-profile", profdata, binary]
        for obj in objects:
            cmd += ["-object", obj]
        export = json.loads(run(cmd))
        return covered_repo_files(export, repo_root, build_dir)
    finally:
        _remove(profraw)
        _remove(profdata)


def build_shard(args, run):
    binary = find_test_binary(args.build_dir)
    objects = other_instrumented_images(binary)
    with open(args.log, encoding="utf-8", errors="replace") as f:
        log_text = f.read()
    tests = parse_class_test_counts(log_text)
    seconds = mac_shards.parse_class_durations(log_text)
    profiles = profile_classes(args.profraw_dir)
    classes = {}
    with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, args.jobs)) as pool:
        futures = {
            pool.submit(_class_files, run, cls, path, binary, objects, args.repo_root, args.build_dir): cls
            for cls, path in profiles.items()
        }
        for future in concurrent.futures.as_completed(futures):
            cls = futures[future]
            try:
                files = future.result()
            except Exception as err:
                _say("left %s out of the map: %s" % (cls, type(err).__name__))
                continue
            classes[cls] = {
                "files": files,
                "tests": tests.get(cls, 0),
                "seconds": round(seconds.get(cls, 0.0), 3),
            }
    tail = os.path.join(args.profraw_dir, TAIL + ".profraw")
    _remove(tail)
    return {
        "schema": SCHEMA,
        "shard": args.shard,
        "classes": {c: classes[c] for c in sorted(classes)},
        "ran_classes": sorted(parse_ran_classes(log_text)),
    }


def _cmd_shard(args, run):
    shard = build_shard(args, run)
    _write_json(args.out, shard)
    _say("shard %d: %d classes mapped, %d ran" % (args.shard, len(shard["classes"]), len(shard["ran_classes"])))
    return 0


# ---------------------------------------------------------------------------
# merge
# ---------------------------------------------------------------------------

def _is_int(value):
    return isinstance(value, int) and not isinstance(value, bool)


def _is_number(value):
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def read_shard(path):
    try:
        with open(path, encoding="utf-8") as f:
            shard = json.load(f)
    except (OSError, ValueError) as err:
        raise MapError("%s is not readable JSON (%s)" % (os.path.basename(path), type(err).__name__))
    name = os.path.basename(path)
    if not isinstance(shard, dict) or shard.get("schema") != SCHEMA or shard.get("shard") not in SHARDS:
        raise MapError("%s: wrong schema or shard number" % name)
    classes, ran = shard.get("classes"), shard.get("ran_classes")
    if not isinstance(classes, dict) or not isinstance(ran, list):
        raise MapError("%s: classes or ran_classes malformed" % name)
    if not all(isinstance(c, str) and CLASS_NAME.match(c) for c in list(classes) + ran):
        raise MapError("%s: a class name is not an identifier" % name)
    for cls, entry in classes.items():
        if (
            not isinstance(entry, dict)
            or not isinstance(entry.get("files"), list)
            or not all(isinstance(p, str) and p and not p.startswith("/") for p in entry["files"])
            or not _is_int(entry.get("tests"))
            or not _is_number(entry.get("seconds"))
        ):
            raise MapError("%s: entry for %s malformed" % (name, cls))
    return shard


def load_shards(in_dir):
    by_shard = {}
    for path in sorted(glob.glob(os.path.join(in_dir, "**", "shard-*.json"), recursive=True)):
        shard = read_shard(path)
        if shard["shard"] in by_shard:
            raise MapError("two maps for shard %d" % shard["shard"])
        by_shard[shard["shard"]] = shard
    missing = [n for n in SHARDS if n not in by_shard]
    if missing:
        raise MapError("missing shard map(s): %s" % ", ".join(str(n) for n in missing))
    return [by_shard[n] for n in SHARDS]


def tracked_sources(run, repo_root):
    """Tracked Swift sources under macOS/Nostromo/ and Shared/*/Sources/."""
    out = run(["git", "-C", repo_root, "ls-files", "-z", "--", "macOS/Nostromo", "Shared"])
    return sorted(
        p for p in out.split("\0")
        if p.endswith(".swift") and (p.startswith(APP_PREFIX) or _SHARED_SOURCE.match(p))
    )


def merge_shards(shards, commit, run_id, tests_passed, tracked, now):
    owner, ran = {}, set()
    for shard in shards:
        ran.update(shard["ran_classes"])
        for cls in shard["classes"]:
            if cls in owner:
                raise MapError("%s is in shard %d and shard %d" % (cls, owner[cls], shard["shard"]))
            owner[cls] = shard["shard"]
    entries = {cls: entry for shard in shards for cls, entry in shard["classes"].items()}
    files = sorted({p for entry in entries.values() for p in entry["files"]})
    if not any(p.startswith(APP_PREFIX) for p in files):
        raise MapError("no covered file under %s: was the app code instrumented?" % APP_PREFIX)
    if not any(p.startswith(KIT_PREFIX) for p in files):
        raise MapError("no covered file under %s: package coverage is missing" % KIT_PREFIX)
    if not ran:
        raise MapError("the shard logs show no class running")
    mapped = len(ran & set(entries))
    if mapped < MIN_MAPPED_SHARE * len(ran):
        raise MapError("only %d of the %d classes that ran have a map entry (need 90%%)" % (mapped, len(ran)))
    ids = {p: i for i, p in enumerate(files)}
    covered = set(files)
    return {
        "schema": SCHEMA,
        "commit": commit,
        "run_id": run_id,
        "generated_at": now.strftime("%Y-%m-%dT%H:%M:%SZ"),
        "full_suite_passed": tests_passed == "success",
        "files": files,
        "classes": {
            cls: {
                "files": sorted(ids[p] for p in entries[cls]["files"]),
                "tests": entries[cls]["tests"],
                "seconds": entries[cls]["seconds"],
                "shard": owner[cls],
            }
            for cls in sorted(entries)
        },
        "empty_classes": sorted(cls for cls, entry in entries.items() if not entry["files"]),
        "uncovered_files": sorted(p for p in tracked if p not in covered),
    }


def render(class_map):
    return json.dumps(class_map, sort_keys=True, separators=(",", ":")) + "\n"


def stats_lines(class_map, size):
    kit = sum(1 for p in class_map["files"] if p.startswith(KIT_PREFIX))
    return [
        "### Mac test class map",
        "",
        "- commit %s, run %d" % (class_map["commit"][:12], class_map["run_id"]),
        "- full suite passed: %s" % ("yes" if class_map["full_suite_passed"] else "no"),
        "- classes mapped: %d (empty: %d)" % (len(class_map["classes"]), len(class_map["empty_classes"])),
        "- covered files: %d (NostromoKit: %d); uncovered sources: %d"
        % (len(class_map["files"]), kit, len(class_map["uncovered_files"])),
        "- map size: %d bytes" % size,
    ]


def _cmd_merge(args, run):
    now = _now(args.now)
    shards = load_shards(args.in_dir)
    tracked = tracked_sources(run, args.repo_root)
    class_map = merge_shards(shards, args.commit, args.run_id, args.tests_passed, tracked, now)
    text = render(class_map)
    size = len(text.encode("utf-8"))
    if size > args.max_bytes:
        raise MapError("map is %d bytes, over the %d-byte cap" % (size, args.max_bytes))
    os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
    with open(args.out, "w", encoding="utf-8") as f:
        f.write(text)
    lines = stats_lines(class_map, size)
    if args.summary:
        with open(args.summary, "a", encoding="utf-8") as f:
            f.write("\n".join(lines) + "\n")
    print("\n".join(lines))
    return 0


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------

def _write_json(path, value):
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        json.dump(value, f, sort_keys=True, separators=(",", ":"))
        f.write("\n")


def _now(value):
    if not value:
        return datetime.datetime.now(datetime.timezone.utc)
    parsed = datetime.datetime.fromisoformat(value.replace("Z", "+00:00"))
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=datetime.timezone.utc)
    return parsed.astimezone(datetime.timezone.utc)


def _commit(value):
    if not re.match(r"^[0-9a-f]{7,40}$", value):
        raise argparse.ArgumentTypeError("commit must be a hex sha")
    return value


def _parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = parser.add_subparsers(dest="command", required=True)
    p = sub.add_parser("shard")
    p.add_argument("--shard", type=int, required=True, choices=SHARDS)
    p.add_argument("--profraw-dir", required=True)
    p.add_argument("--build-dir", required=True)
    p.add_argument("--log", required=True)
    p.add_argument("--repo-root", required=True)
    p.add_argument("--out", required=True)
    p.add_argument("--jobs", type=int, default=os.cpu_count() or 1)
    p = sub.add_parser("merge")
    p.add_argument("--in", dest="in_dir", required=True)
    p.add_argument("--out", required=True)
    p.add_argument("--commit", required=True, type=_commit)
    p.add_argument("--run-id", required=True, type=int)
    p.add_argument("--tests-passed", required=True)
    p.add_argument("--repo-root", required=True)
    p.add_argument("--summary")
    p.add_argument("--max-bytes", type=int, default=MAX_MAP_BYTES)
    p.add_argument("--now")
    return parser.parse_args(argv)


def main(argv=None, run=None):
    args = _parse_args(argv)
    run = run or _run_subprocess
    try:
        if args.command == "shard":
            return _cmd_shard(args, run)
        return _cmd_merge(args, run)
    except (MapError, OSError, ValueError, subprocess.CalledProcessError) as err:
        _say("error: %s" % err)
        return 1


if __name__ == "__main__":
    sys.exit(main())
