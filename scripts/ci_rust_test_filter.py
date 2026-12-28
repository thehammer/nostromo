#!/usr/bin/env python3
"""Pick the Rust test binaries a pull request needs, for the Linux `Rust tests` job.

    git diff -z --no-renames --name-only HEAD^1 HEAD \\
        | python3 -I scripts/ci_rust_test_filter.py [--root DIR] [--summary PATH]

Only a change confined to `tests/` is narrowed. On a selection, prints ONE line of cargo target flags for
`cargo nextest run`: `--test <name>` pairs sorted by name. Flags, never a filter expression: binaries left
out are then neither built nor run. On the full suite it prints NOTHING. A reason and the counts always go
to stderr, and `--summary` appends a markdown block to the given file. Any internal error prints nothing on
stdout and exits 1, which the workflow also treats as the full suite. The job asks only on `pull_request`;
push to `main` and dispatches always run everything.

Full suite (the first that applies):
  * no paths, or a path that is not a plain repo-relative name;
  * nothing left after dropping docs that no Rust test can read (`ci_changes._code_skippable`);
  * any other path that is not `tests/<name>.rs` or `tests/<dir>/**/*.rs` outside `tests/fixtures/`. That
    includes everything under `src/`: a test can depend on a changed file through other modules without
    naming it, so matching names is not a sound way to leave tests out;
  * a support file under `tests/<dir>/` that was deleted, or that no test includes;
  * a change that selects nothing, a test name that is not `[A-Za-z0-9_]+`, or a selection of at least
    `RUN_ALL_SHARE` of all `tests/*.rs` (too little to save).

Rules. A test's "include closure" is its file plus everything it pulls in, transitively, through
`#[path = ...]`, `include!(...)`, `mod name;`, and `include_str!` / `include_bytes!` of a `.rs` file under
`tests/` (commented-out lines do not count).
  * a changed `tests/<name>.rs` selects that binary and every test whose closure holds it;
  * a changed support file selects every test whose closure holds it;
  * every selection also holds the "tests-tree readers": the tests whose closure can read other files under
    `tests/` at run time, so that a change to any of them may fail it. They are found in the sources on each
    run (`tests_tree_reads`), not listed: a test that names a path under `tests/`, or that holds the bare
    repo root and so could go anywhere from it. This takes in some that only read `src/`.

Both the closure and the readers are found by matching text, so an unusual shape could escape them: a `git`
or `grep` run in the default directory, say, or a `path` inside `cfg_attr`. No test has one.
`tests/ci_policy/test_rust_test_filter.py` guards the likely ones: it fails on a test that lists directories
and is neither a reader nor explained there, and on a file in `src/` (whose unit tests are not selected) that
names a path under `tests/` outside the fixtures or holds the bare `CARGO_MANIFEST_DIR`.

Standard library only; Python 3.9+.
"""

import argparse
import importlib.util
import os
import posixpath
import re
import sys

_HERE = os.path.dirname(os.path.abspath(__file__))

# At or above this share of all `tests/*.rs` selecting saves too little: run everything.
RUN_ALL_SHARE = 0.75
# How many selected names the step summary lists.
SUMMARY_NAMES = 60

_NAME_RE = re.compile(r"[A-Za-z0-9_]+")
_PATH_ATTR_RE = re.compile(r'#!?\[\s*path\s*=\s*"([^"]+)"\s*\]')
_INCLUDE_RE = re.compile(r'\binclude!\s*\(\s*"([^"]+)"')
_MOD_RE = re.compile(
    r"^\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z0-9_]+)\s*;", re.M
)
_INCLUDE_TEXT_RE = re.compile(r'\binclude_(?:str|bytes)!\s*\(\s*"([^"]+\.rs)"')

# Code that can read files under `tests/` at run time. A match too many only runs one more test.
_TESTS_TREE_RES = (
    # A literal path to `tests` or into it. Not `tests/fixtures` (also as two joins) nor a file that is not
    # `.rs`: a change to either runs everything.
    re.compile(
        r'"(?:[^"\s]*/)?tests(?:/(?!fixtures[/"])(?![^"\s]*\.(?!rs")\w+")[^"\s]*)?"'
        r'(?!\s*\)\s*\.join\(\s*"fixtures[/"])'
    ),
    # The repo root, unless a literal path completes it on the spot.
    re.compile(
        r'CARGO_MANIFEST_DIR(?!"\s*\)[\s)]*(?:,\s*"/\w|\.join\(\s*(?:format!\(\s*)?"\w))'
    ),
    # The working directory of a test, which is the repo root, and the test's own path.
    re.compile(r'\bcurrent_dir\(\)|\bfile!\(\)|\b(?:Path::new|PathBuf::from|read_dir|WalkDir::new)\(\s*"\./?"'),
)


def _classifier():
    spec = importlib.util.spec_from_file_location("ci_changes", os.path.join(_HERE, "ci_changes.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _read(root, path):
    with open(os.path.join(root, path), encoding="utf-8", errors="replace") as f:
        return f.read()


def _is_file(root, path):
    return os.path.isfile(os.path.join(root, path))


def _code(text):
    """`text` without its whole-line `//` comments."""
    return "\n".join(line for line in text.splitlines() if not line.strip().startswith("//"))


def tests_tree_reads(text):
    """The snippets of a Rust source that let it read files under `tests/` at run time; empty if none."""
    code = _code(text)
    return [found.group(0) for pattern in _TESTS_TREE_RES for found in pattern.finditer(code)]


def _references(path, text):
    """The repo-relative paths `path` (with contents `text`) may pull in; some may not exist."""
    code = _code(text)
    here = posixpath.dirname(path)
    found = [posixpath.join(here, x) for x in _PATH_ATTR_RE.findall(code) + _INCLUDE_RE.findall(code)]
    # Text of a file under `src/` or elsewhere needs no following: a change to it runs everything.
    texts = [posixpath.normpath(posixpath.join(here, x)) for x in _INCLUDE_TEXT_RE.findall(code)]
    found += [x for x in texts if x.startswith("tests/")]
    # `mod name;` looks beside a `mod.rs` or a top-level test. Other files may also look in a directory
    # named after themselves; trying both only ever over-selects.
    bases = [here]
    stem = posixpath.basename(path)[: -len(".rs")]
    if here != "tests" and stem != "mod":
        bases.append(posixpath.join(here, stem))
    for name in _MOD_RE.findall(code):
        for base in bases:
            found += [posixpath.join(base, name + ".rs"), posixpath.join(base, name, "mod.rs")]
    return [posixpath.normpath(p) for p in found]


def _closure(root, start, cache):
    """`start` and every path it pulls in, transitively, whether or not the file exists.

    `cache` maps each path to (what it references, whether it can read the tests tree).
    """
    seen = set()
    todo = [start]
    while todo:
        path = todo.pop()
        if path in seen:
            continue
        seen.add(path)
        if path not in cache:
            text = _read(root, path) if _is_file(root, path) else ""
            cache[path] = (_references(path, text), bool(tests_tree_reads(text)))
        todo += cache[path][0]
    return seen


def _load_tests(root):
    """`({test name: its include closure}, the names of the tests-tree readers)` for every `tests/*.rs`."""
    tests_dir = os.path.join(root, "tests")
    names = [f[: -len(".rs")] for f in os.listdir(tests_dir) if f.endswith(".rs") and _is_file(tests_dir, f)]
    cache = {}
    closures = {name: _closure(root, "tests/%s.rs" % name, cache) for name in names}
    return closures, {name for name, files in closures.items() if any(cache[path][1] for path in files)}


def _kind(path):
    """`test` (a top-level test file), `support`, or None (anything else runs everything)."""
    segments = path.split("/")
    if not path.endswith(".rs") or segments[0] != "tests" or segments[1] == "fixtures":
        return None
    return "test" if len(segments) == 2 else "support"


def _full(reason):
    return None, reason, []


def _select(paths, root):
    changes = _classifier()
    if not paths:
        return _full("no changed paths")
    for path in paths:
        if not changes._is_plain_repo_path(path):
            return _full("unusual path %r" % path)
    paths = [p for p in paths if not changes._code_skippable(p)]
    if not paths:
        return _full("only paths that cannot affect Rust")
    for path in paths:
        if _kind(path) is None:
            return _full("%r can affect any test" % path)

    closures, readers = _load_tests(root)
    selected = set()
    for path in paths:
        users = {name for name, files in closures.items() if path in files}
        if _kind(path) == "support":
            if not _is_file(root, path):
                return _full("%r was deleted or renamed" % path)
            if not users:
                return _full("no test includes %r" % path)
        selected |= users
    if not selected:
        return _full("the change selects nothing")
    selected |= readers

    names = sorted(selected)
    for name in names:
        if not _NAME_RE.fullmatch(name):
            return _full("test name %r is not safe to pass on" % name)
    if len(names) >= RUN_ALL_SHARE * len(closures):
        return _full("%d of %d test binaries are affected" % (len(names), len(closures)))
    args = [word for name in names for word in ("--test", name)]
    return args, "%d changed path(s), %d tests that read the tests tree" % (len(paths), len(readers)), names


def select(paths, root):
    """`(args, reason, selected_test_names)` for the changed `paths`; `args` is None for the full suite."""
    try:
        return _select(list(paths), str(root))
    except Exception as e:  # fail open: run everything
        return _full("selection failed: %r" % e)


def _total_binaries(root):
    try:
        return sum(1 for f in os.listdir(os.path.join(root, "tests")) if f.endswith(".rs"))
    except OSError:
        return 0


def _summary(args, reason, names, total):
    if args is None:
        return "Rust tests: full suite (%s)\n" % reason
    lines = ["Rust tests: %d of %d test binaries selected (%s)" % (len(names), total, reason), ""]
    lines += ["- `%s`" % name for name in names[:SUMMARY_NAMES]]
    if len(names) > SUMMARY_NAMES:
        lines.append("- ... and %d more" % (len(names) - SUMMARY_NAMES))
    return "\n".join(lines) + "\n"


def main(argv=None):
    try:
        parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
        parser.add_argument("--root", default=os.path.dirname(_HERE))
        parser.add_argument("--summary")
        options = parser.parse_args(argv)
        paths = _classifier().parse_nul_separated(sys.stdin.buffer.read())
        args, reason, names = select(paths, options.root)
        total = _total_binaries(options.root)
        if args is None:
            print("Rust tests: full suite (%s)" % reason, file=sys.stderr)
        else:
            print(
                "Rust tests: %d test binaries selected, %d skipped (%s)" % (len(names), total - len(names), reason),
                file=sys.stderr,
            )
        if options.summary:
            with open(options.summary, "a", encoding="utf-8", errors="replace") as f:
                f.write(_summary(args, reason, names, total))
        # Last, so that a failure above leaves stdout empty.
        if args is not None:
            print(" ".join(args))
    except Exception as e:
        print("ci_rust_test_filter: %r" % e, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
