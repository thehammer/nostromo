#!/usr/bin/env python3
"""The commit a push to `main` is classified against: the head of the last green run on `main`.

    python3 -I scripts/ci_push_base.py                        # in `Classify changed paths`, on push
    python3 -I scripts/ci_push_base.py --dry-run --head SHA   # says what it would pick, and why

Prints exactly one line, `base=<40 hex>`, or nothing. Nothing means "run everything". The step takes
only that exact line, so every doubt here is safe.

Why not `before..after`: a pending push run can be replaced by a newer one, and a run can fail. In
both cases nobody has verified that range, so the next push has to include it. The base is the
newest green push run or the newest green scheduled full run, whichever is closer to HEAD, and it
must be an ancestor of HEAD within the last 300 commits. While `main` is red, every push therefore
re-tests everything touched since it was last green (docs/ci.md, "main: push runs, the scheduled
full run and the red-main issue").

Nothing is printed for a force push, a first push, no green run, or a green commit that is not an
ancestor (all exit 0), nor for an API or git error (exit 1). Environment: REPO, GH_TOKEN, HEAD_SHA,
BEFORE and FORCED (the last two from the push event). Standard library only; Python 3.9+.
"""

import argparse
import importlib.util
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
FETCH_DEPTH = 300
_SHA = re.compile(r"[0-9a-f]{40}")


def _load(filename):
    """A sibling script, imported by path (`-I` keeps the script's directory off sys.path)."""
    spec = importlib.util.spec_from_file_location(filename[:-3], os.path.join(HERE, filename))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


main_runs = _load("ci_main_runs.py")


def _is_sha(value):
    return isinstance(value, str) and _SHA.fullmatch(value) is not None


def event_fallback(env):
    """Why this push cannot be classified against an older run, or None when it can."""
    before = env.get("BEFORE", "")
    if env.get("FORCED") != "false":
        return "a force push (or the event does not say)"
    if not _is_sha(before) or set(before) == {"0"}:
        return "the first push of the branch (or no previous commit in the event)"
    if not _is_sha(env.get("HEAD_SHA", "")):
        return "no head commit"
    return None


class Git:
    def __init__(self, cwd, env):
        self.cwd, self.env = cwd, env

    def run(self, *args, check=True):
        return subprocess.run(["git", *args], cwd=self.cwd, env=self.env, check=check,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, universal_newlines=True)

    def deepen(self, head):
        """Get the recent history of a shallow checkout. Never fetch into a complete clone: `--depth`
        would cut that clone's history (a dry run happens in somebody's real repository)."""
        if self.run("rev-parse", "--is-shallow-repository").stdout.strip() != "true":
            return
        self.run("fetch", "--no-tags", "--quiet", "--filter=blob:none", "--depth=%d" % FETCH_DEPTH, "origin", head)

    def distance(self, base, head):
        """Commits from `base` to `head`, or None when `base` is not an ancestor in the history at hand."""
        if self.run("merge-base", "--is-ancestor", base, head, check=False).returncode != 0:
            return None
        return int(self.run("rev-list", "--count", "%s..%s" % (base, head)).stdout)


def find_base(call, repo, head, git, log):
    """The closest green ancestor of `head`, or None. `log(line)` gets one line per candidate."""
    greens = [(kind, main_runs.newest_green(call, repo, kind)) for kind in ("push", "full")]
    greens = [(kind, run) for kind, run in greens if run is not None and _is_sha(run.get("head_sha"))]
    if not greens:
        log("no green run on main")
        return None
    git.deepen(head)
    found = []
    for kind, run in greens:
        distance = git.distance(run["head_sha"], head)
        log("candidate: green %s run %s at %s, %s" % (
            kind, run["id"], run["head_sha"],
            "not an ancestor in the last %d commits" % FETCH_DEPTH if distance is None
            else "%d commit(s) back" % distance))
        if distance is not None:
            found.append((distance, run["head_sha"]))
    return min(found)[1] if found else None


def main(argv=None, env=None, api=None, cwd=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--dry-run", action="store_true", help="explain the choice; needs --head")
    parser.add_argument("--head", help="with --dry-run: the commit to classify")
    args = parser.parse_args(argv)
    env = os.environ if env is None else env
    if args.dry_run != bool(args.head):
        parser.error("--dry-run and --head go together")

    def log(line):
        print(line, file=sys.stdout if args.dry_run else sys.stderr)

    try:
        head = args.head or env.get("HEAD_SHA", "")
        reason = None if args.dry_run else event_fallback(env)
        if reason:
            log("run everything: " + reason)
            return 0
        if not _is_sha(head):
            raise ValueError("--head must be a full commit sha")
        call = main_runs.api(env["GH_TOKEN"]) if api is None else api
        base = find_base(call, env["REPO"], head, Git(cwd or ".", dict(env)), log)
    except Exception as exc:  # noqa: BLE001 - the step runs everything when this prints no base
        print("run everything: %s: %s" % (type(exc).__name__, exc), file=sys.stderr)
        return 1
    if base is None:
        log("run everything: no usable green run")
    elif args.dry_run:
        log("choice: classify %s..%s" % (base, head))
    else:
        print("base=" + base)
    return 0


if __name__ == "__main__":
    sys.exit(main())
