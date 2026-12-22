"""Shared helpers for the tests/mac_release suite (distribution M4)."""
import os
import subprocess

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
SCRIPT = os.path.join(REPO, "scripts", "release", "mac-release.sh")
RENDER = os.path.join(REPO, "scripts", "release", "render_cask.py")
TEMPLATE = os.path.join(REPO, "dist", "homebrew", "nostromo.rb.template")
ZAP_PATHS = os.path.join(REPO, "dist", "homebrew", "zap-paths.txt")
DOC = os.path.join(REPO, "docs", "release-mac.md")

SENTINEL_ID = "SENTINEL-DEV-ID-7f3a91"
SENTINEL_PROFILE = "SENTINEL-NOTARY-PROFILE-c24d08"
CREDS = {"NOSTROMO_DEVELOPER_ID": SENTINEL_ID, "NOSTROMO_NOTARY_PROFILE": SENTINEL_PROFILE}


def clean_env(home, **extra):
    """An explicit environment, independent of the caller's: nothing leaks in or out."""
    env = {
        "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
        "HOME": home,
        "GIT_CONFIG_GLOBAL": os.devnull,
        "GIT_CONFIG_SYSTEM": os.devnull,
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_AUTHOR_NAME": "t",
        "GIT_AUTHOR_EMAIL": "t@example.invalid",
        "GIT_COMMITTER_NAME": "t",
        "GIT_COMMITTER_EMAIL": "t@example.invalid",
        "GIT_TERMINAL_PROMPT": "0",
    }
    env.update(extra)
    return env


def run(cmd, env, cwd=None, timeout=120):
    return subprocess.run(cmd, env=env, cwd=cwd, capture_output=True, text=True, timeout=timeout)


def git(args, cwd, env):
    r = run(["git"] + args, env, cwd=cwd)
    if r.returncode != 0:
        raise AssertionError("git %s failed: %s" % (" ".join(args), r.stderr))
    return r.stdout.strip()


def zap_lines():
    with open(ZAP_PATHS, encoding="utf-8") as f:
        return [ln.strip() for ln in f if ln.strip() and not ln.strip().startswith("#")]


def read(path):
    with open(path, encoding="utf-8") as f:
        return f.read()
