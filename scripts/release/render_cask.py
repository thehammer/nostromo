#!/usr/bin/env python3
"""Render dist/homebrew/nostromo.rb.template into a cask.

  render_cask.py --version X.Y.Z --sha256 HEX --repo owner/repo --out PATH [--template PATH] [--zap-paths PATH]

The zap list comes from dist/homebrew/zap-paths.txt (one path per line, `#` comments), so the cask, the docs
and the tests share one constant. Nothing secret is read or written here.
"""
import argparse
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
HOMEBREW = os.path.join(HERE, "..", "..", "dist", "homebrew")


def zap_paths(path):
    with open(path, encoding="utf-8") as f:
        return [ln.strip() for ln in f if ln.strip() and not ln.strip().startswith("#")]


def render(template, version, sha256, repo, zaps):
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise ValueError("version must look like X.Y.Z")
    if not re.fullmatch(r"[0-9a-f]{64}", sha256):
        raise ValueError("sha256 must be 64 lowercase hex digits")
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo):
        raise ValueError("repo must look like owner/repo")
    if not zaps:
        raise ValueError("the zap list is empty")
    trash = ",\n".join('    "%s"' % p for p in zaps)
    out = template
    for key, value in (("@VERSION@", version), ("@SHA256@", sha256), ("@GITHUB_REPO@", repo), ("@ZAP_TRASH@", trash)):
        out = out.replace(key, value)
    left = re.findall(r"@[A-Z_]+@", out)
    if left:
        raise ValueError("unfilled placeholders: %s" % ", ".join(sorted(set(left))))
    return out


def main(argv):
    ap = argparse.ArgumentParser()
    ap.add_argument("--version", required=True)
    ap.add_argument("--sha256", required=True)
    ap.add_argument("--repo", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--template", default=os.path.join(HOMEBREW, "nostromo.rb.template"))
    ap.add_argument("--zap-paths", default=os.path.join(HOMEBREW, "zap-paths.txt"))
    a = ap.parse_args(argv)
    with open(a.template, encoding="utf-8") as f:
        template = f.read()
    try:
        text = render(template, a.version, a.sha256, a.repo, zap_paths(a.zap_paths))
    except ValueError as e:
        print("render_cask: %s" % e, file=sys.stderr)
        return 1
    os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
    with open(a.out, "w", encoding="utf-8") as f:
        f.write(text)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
