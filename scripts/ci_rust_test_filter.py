#!/usr/bin/env python3
"""Pick the Rust test binaries a pull request needs, for the Linux `Rust tests` job.

    git diff -z --no-renames --name-only HEAD^1 HEAD \\
        | python3 -I scripts/ci_rust_test_filter.py [--root DIR] [--summary PATH]

On a selection, prints ONE line of cargo target flags for `cargo nextest run`, in this order:
`--lib`, `--bins`, then `--test <name>` pairs sorted by name. Flags, never a filter expression:
binaries left out are then neither built nor run. On the full suite it prints NOTHING. A reason and the
counts always go to stderr, and `--summary` appends a markdown block to the given file. Any internal
error prints nothing on stdout and exits 1, which the workflow also treats as the full suite. The job
asks only on `pull_request`; push to `main` and dispatches always run everything.

Full suite (the first that applies):
  * no paths, or a path that is not a plain repo-relative name;
  * nothing left after dropping docs that no Rust test can read (`ci_changes._code_skippable`);
  * any other path that is not `src/**/*.rs` (except `src/lib.rs` and `src/bin/**`, which are full),
    `tests/<name>.rs` or `tests/<dir>/**/*.rs` outside `tests/fixtures/`;
  * a changed `src` file that no longer exists (deleted, or the old side of a rename);
  * a changed support file under `tests/<dir>/` that no test includes;
  * a test name that is not `[A-Za-z0-9_]+`, an empty selection, or a selection of at least
    `RUN_ALL_SHARE` of all `tests/*.rs` (too little to save).

Rules. A test's "include closure" is its file plus everything it pulls in, transitively, through
`#[path = ...]`, `include!(...)` and `mod name;` (commented-out lines do not count).
  * a changed `tests/<name>.rs` selects that binary;
  * a changed support file selects every test whose closure holds it;
  * a changed `src` file selects `--lib`, `--bins`, every test whose closure mentions `CARGO_BIN_EXE`
    (it runs the real daemon) or has a `"src/`-style literal (it reads source text), and every test
    whose closure mentions `nostromo` plus the changed module's name or one of its top-level `pub` items.

KNOWN BLIND SPOT: this is a heuristic, not a proof. Every module under `src/` is reachable from every
other, so no sound analysis would save anything. A test that reaches the changed code only through other
modules is missed, and so is a test that scans `tests/` for text when only `tests/` files change. The
run on `main` after the merge (and `make ci-remote`, which dispatches) runs everything and is the net.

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
_SOURCE_LITERAL_RE = re.compile(r'"(?:(?:\.\./)+|/)?src(?:/|")')
_PUB_ITEM_RE = re.compile(
    r"^pub(?:\([^)]*\))?\s+(?:async\s+|const\s+|unsafe\s+)*"
    r"(?:fn|struct|enum|trait|type|const|static|mod|union)\s+([A-Za-z_][A-Za-z0-9_]*)",
    re.M,
)
_MACRO_RE = re.compile(r"#\[macro_export\]\s*(?:#\[[^\]]*\]\s*)*macro_rules!\s+([A-Za-z_][A-Za-z0-9_]*)")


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


def _references(path, text):
    """The repo-relative paths `path` (with contents `text`) may pull in; some may not exist."""
    code = "\n".join(line for line in text.splitlines() if not line.strip().startswith("//"))
    here = posixpath.dirname(path)
    found = [posixpath.join(here, x) for x in _PATH_ATTR_RE.findall(code) + _INCLUDE_RE.findall(code)]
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
    """`{path: text}` of `start` and everything it pulls in that exists."""
    seen = {}
    todo = [start]
    while todo:
        path = todo.pop()
        if path in seen:
            continue
        if path not in cache:
            if not _is_file(root, path):
                continue
            text = _read(root, path)
            cache[path] = (text, _references(path, text))
        seen[path] = cache[path][0]
        todo += cache[path][1]
    return seen


def _source_names(root, path):
    """The words that mark a direct user of `src` file `path`: its module name and top-level `pub` items."""
    parts = path.split("/")
    module = parts[-2] if parts[-1] == "mod.rs" else parts[-1][: -len(".rs")]
    text = _read(root, path)
    return {module, *_PUB_ITEM_RE.findall(text), *_MACRO_RE.findall(text)}


def _kind(path):
    """`src`, `test` (a top-level test file), `support`, or None (anything else runs everything)."""
    segments = path.split("/")
    if not path.endswith(".rs"):
        return None
    if segments[0] == "src":
        return None if path == "src/lib.rs" or segments[1] == "bin" else "src"
    if segments[0] != "tests" or len(segments) < 2:
        return None
    if len(segments) == 2:
        return "test"
    return None if segments[1] == "fixtures" else "support"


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
    for path in paths:
        if _kind(path) == "src" and not _is_file(root, path):
            return _full("%r was deleted or renamed" % path)

    tests_dir = os.path.join(root, "tests")
    binaries = sorted(
        f[: -len(".rs")] for f in os.listdir(tests_dir) if f.endswith(".rs") and _is_file(tests_dir, f)
    )
    cache = {}
    closures = {name: _closure(root, "tests/%s.rs" % name, cache) for name in binaries}

    selected = set()
    words = set()
    for path in paths:
        kind = _kind(path)
        if kind == "src":
            words |= _source_names(root, path)
        elif kind == "test":
            name = path[len("tests/") : -len(".rs")]
            if name in closures:
                selected.add(name)
        else:
            users = {name for name, files in closures.items() if path in files}
            if not users:
                return _full("no test includes %r" % path)
            selected |= users

    flags = []
    if words:
        flags = ["--lib", "--bins"]
        uses = re.compile(r"\b(?:%s)\b" % "|".join(map(re.escape, sorted(words))))
        for name, files in closures.items():
            text = "\n".join(files.values())
            if (
                "CARGO_BIN_EXE" in text
                or _SOURCE_LITERAL_RE.search(text)
                or ("nostromo" in text and uses.search(text))
            ):
                selected.add(name)

    for name in sorted(selected):
        if not _NAME_RE.fullmatch(name):
            return _full("test name %r is not safe to pass on" % name)
    if not selected and not flags:
        return _full("the change selects nothing")
    if selected and len(selected) >= RUN_ALL_SHARE * len(binaries):
        return _full("%d of %d test binaries are affected" % (len(selected), len(binaries)))

    names = sorted(selected)
    for name in names:
        flags += ["--test", name]
    return flags, "affected by %d changed path(s)" % len(paths), names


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
