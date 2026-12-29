"""Shared fakes for the self-hosted macOS pool tests (not a test module).

Nothing here may reach a real host tool. Three layers keep that true:

* `FakeCommands` replaces `supervisor.Commands`: it records every argv, keeps a tiny in-memory
  Tart (clone/delete/list) and returns canned results for `security`, `sysctl` and friends.
* `FakeGitHub` is the `transport` for `supervisor.GitHub`: an in-memory REST API that records
  every request (method, path, headers, body).
* `install_stub_bin()` puts a directory of `exit 99` stubs for every host tool first on PATH
  for the whole suite; `HarnessCase` fails any test after which a stub left its marker file.

Run the suite with:
    python3 -I -m unittest discover -s tests/selfhosted -v
"""

import base64
import collections
import importlib.machinery
import importlib.util
import io
import itertools
import json
import os
import re
import shutil
import signal
import sys
import tempfile
import unittest
import urllib.parse
from contextlib import redirect_stderr, redirect_stdout
from unittest import mock

sys.dont_write_bytecode = True

HERE = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.dirname(os.path.dirname(HERE))
SELFHOSTED_DIR = os.path.join(REPO_ROOT, "scripts", "selfhosted")
VM_DIR = os.path.join(SELFHOSTED_DIR, "vm")
FIXTURES = os.path.join(HERE, "fixtures")

if SELFHOSTED_DIR not in sys.path:
    sys.path.insert(0, SELFHOSTED_DIR)

import supervisor as sv  # noqa: E402
import trust  # noqa: E402

REPO = "acme/widgets"
HOST = "MINI1"
IMAGE = "nostromo-ci-xcode-26.4.1-20260101"
# Deliberately shaped like none of the redaction patterns, so a leak cannot be hidden by them.
TOKEN = "tkn-Qx7v-not-a-ghp-shape-93k2"
LABEL = sv.LABEL
EPOCH = 1800000000.0

# Every host tool a test must never reach. `shellcheck` is deliberately absent: a test runs it.
STUB_TOOLS = ("tart", "launchctl", "security", "softnet", "memory_pressure", "pmset", "sysctl",
              "defaults", "pgrep", "renice", "lsappinfo", "git")

Usage = collections.namedtuple("Usage", "total used free")

_runnerctl_module = []


def load_runnerctl():
    """The `runnerctl` script (no .py suffix) as a module."""
    if not _runnerctl_module:
        path = os.path.join(SELFHOSTED_DIR, "runnerctl")
        loader = importlib.machinery.SourceFileLoader("runnerctl", path)
        spec = importlib.util.spec_from_loader("runnerctl", loader)
        module = importlib.util.module_from_spec(spec)
        loader.exec_module(module)
        _runnerctl_module.append(module)
    return _runnerctl_module[0]


# ---------------------------------------------------------------------------
# Stub bin directory: any real tool call fails the test that made it
# ---------------------------------------------------------------------------

_stub = {"refs": 0, "root": None, "bin": None, "markers": None, "old_path": None}


def install_stub_bin():
    if _stub["refs"] == 0:
        root = tempfile.mkdtemp(prefix="selfhosted-stubs-")
        bin_dir = os.path.join(root, "bin")
        markers = os.path.join(root, "markers")
        os.mkdir(bin_dir)
        os.mkdir(markers)
        for tool in STUB_TOOLS:
            path = os.path.join(bin_dir, tool)
            with open(path, "w") as f:
                f.write("#!/bin/sh\n"
                        "echo \"%s $*\" >> \"%s/%s.called\"\n"
                        "exit 99\n" % (tool, markers, tool))
            os.chmod(path, 0o755)
        _stub.update(root=root, bin=bin_dir, markers=markers, old_path=os.environ.get("PATH", ""))
        os.environ["PATH"] = bin_dir + os.pathsep + _stub["old_path"]
    _stub["refs"] += 1


def uninstall_stub_bin():
    _stub["refs"] -= 1
    if _stub["refs"] == 0:
        os.environ["PATH"] = _stub["old_path"]
        shutil.rmtree(_stub["root"], ignore_errors=True)
        _stub.update(root=None, bin=None, markers=None, old_path=None)


def stub_bin_dir():
    return _stub["bin"]


def stub_calls():
    """Lines recorded by stubs that were executed (empty when no real tool was reached)."""
    out = []
    for name in sorted(os.listdir(_stub["markers"])):
        with open(os.path.join(_stub["markers"], name)) as f:
            out.extend(f.read().splitlines())
    return out


def clear_stub_calls():
    for name in os.listdir(_stub["markers"]):
        os.unlink(os.path.join(_stub["markers"], name))


# ---------------------------------------------------------------------------
# Time
# ---------------------------------------------------------------------------

class FakeClock(object):
    def __init__(self, start=EPOCH):
        self.now = start

    def __call__(self):
        return self.now

    def advance(self, seconds):
        self.now += seconds


class FakeSleep(object):
    """Never sleeps: advances the fake clock, counts calls and runs an optional hook(call_number).
    A runaway loop fails the test instead of hanging it."""

    def __init__(self, clock, limit=500):
        self.clock = clock
        self.limit = limit
        self.calls = []
        self.hook = None

    def __call__(self, seconds):
        self.calls.append(seconds)
        if len(self.calls) > self.limit:
            raise AssertionError("the supervisor loop never stopped (%d sleeps)" % self.limit)
        self.clock.advance(seconds)
        if self.hook is not None:
            self.hook(len(self.calls))


# ---------------------------------------------------------------------------
# Commands (Tart, security, sysctl, ...)
# ---------------------------------------------------------------------------

class FakeProcess(object):
    def __init__(self, argv, log_path):
        self.argv = list(argv)
        self.log_path = log_path
        self.vm = self.argv[-1]
        self.returncode = None
        self.terminated = False

    def poll(self):
        return self.returncode

    def terminate(self):
        self.terminated = True
        if self.returncode is None:
            self.returncode = -15

    def kill(self):
        if self.returncode is None:
            self.returncode = -9

    def exit(self, code=0):
        self.returncode = code


class FakeCommands(object):
    def __init__(self, token=TOKEN, images=(IMAGE,)):
        self.token = token
        self.vms = list(images)          # what `tart list` shows
        self.pressure = "1"              # sysctl kern.memorystatus_vm_pressure_level; None = fails
        self.available = {"tart", "softnet"}
        self.exec_result = sv.Result(0, "OK   xcode\nOK   runner\n")
        self.spawn_error = None
        self.calls = []                  # argv of every run()
        self.spawned = []                # FakeProcess of every spawn()
        self.responders = []             # (prefix tuple, Result or callable(argv) -> Result)

    # -- the Commands interface ----------------------------------------------------------------
    def run(self, argv, timeout=120):
        argv = [str(a) for a in argv]
        self.calls.append(argv)
        for prefix, value in self.responders:
            if tuple(argv[:len(prefix)]) == prefix:
                return value(argv) if callable(value) else value
        return self._default(argv)

    def spawn(self, argv, log_path):
        if self.spawn_error is not None:
            raise self.spawn_error
        proc = FakeProcess(argv, log_path)
        self.spawned.append(proc)
        return proc

    def which(self, name):
        return "/opt/homebrew/bin/" + name if name in self.available else None

    # -- test controls -------------------------------------------------------------------------
    def respond(self, prefix, value):
        self.responders.insert(0, (tuple(prefix), value))

    def tart_calls(self, *sub):
        return [a for a in self.calls if a[:1] == ["tart"] and a[1:1 + len(sub)] == list(sub)]

    def tools_called(self):
        return sorted(set(a[0] for a in self.calls))

    def deleted_vms(self):
        return [a[2] for a in self.tart_calls("delete")]

    def cloned_vms(self):
        return [a[3] for a in self.tart_calls("clone")]

    def run_vms(self):
        return [n for n in self.vms if n.startswith(sv.RUN_PREFIX)]

    def live_processes(self):
        return [p for p in self.spawned if p.poll() is None]

    # -- canned behaviour ----------------------------------------------------------------------
    def _default(self, argv):
        tool = argv[0]
        if tool == "security":
            if self.token:
                return sv.Result(0, self.token + "\n")
            return sv.Result(44, "", "The specified item could not be found in the keychain.")
        if tool == "sysctl":
            if self.pressure is None:
                return sv.Result(1, "", "sysctl: unknown oid")
            return sv.Result(0, "%s\n" % self.pressure)
        if tool == "tart":
            return self._tart(argv)
        if tool == "git":
            return sv.Result(0, "0123456789abcdef0123456789abcdef01234567\n")
        if tool == "defaults":
            return sv.Result(0, "operator\n")
        if tool == "pmset":
            return sv.Result(0, "Currently in use:\n sleep                0\n")
        if tool == "pgrep":
            return sv.Result(1)
        return sv.Result(0)

    def _tart(self, argv):
        sub = argv[1] if len(argv) > 1 else ""
        if sub == "--version":
            return sv.Result(0, "2.30.0\n")
        if sub == "list" and "--format" in argv:
            live = {p.vm for p in self.spawned if p.returncode is None}
            return sv.Result(0, json.dumps([{"Name": n, "Running": n in live} for n in self.vms]))
        if sub == "list":
            return sv.Result(0, "".join(n + "\n" for n in self.vms))
        if sub == "clone":
            if argv[2] not in self.vms:
                return sv.Result(1, "", "the VM %s does not exist" % argv[2])
            self.vms.append(argv[3])
            return sv.Result(0)
        if sub == "stop":
            for p in self.spawned:
                if p.vm == argv[2] and p.returncode is None:
                    p.returncode = 0
            return sv.Result(0)
        if sub == "delete":
            if argv[2] in self.vms:
                self.vms.remove(argv[2])
                return sv.Result(0)
            return sv.Result(1, "", "the VM %s does not exist" % argv[2])
        if sub == "run" and "--help" in argv:
            return sv.Result(0, "OPTIONS:\n  --no-graphics\n  --no-clipboard\n  --net-softnet\n"
                                "  --dir <dir>\n  --no-audio\n")
        if sub == "ip":
            return sv.Result(0, "192.0.2.7\n")
        if sub == "exec":
            return self.exec_result
        return sv.Result(0)


# ---------------------------------------------------------------------------
# GitHub REST API
# ---------------------------------------------------------------------------

class Request(object):
    def __init__(self, method, url, headers, body):
        self.method = method
        self.url = url
        parts = urllib.parse.urlsplit(url)
        self.path = parts.path
        self.query = parts.query
        self.headers = dict(headers)
        self.body = body.decode("utf-8") if body is not None else None
        self.json = json.loads(self.body) if self.body else None

    def __repr__(self):
        return "%s %s" % (self.method, self.path)


class FakeGitHub(object):
    """In-memory repo-level Actions API: just what `supervisor.GitHub` calls."""

    def __init__(self, repo=REPO, token=TOKEN):
        self.repo = repo
        self.token = token
        self.requests = []
        self.runners = {}                # id -> runner dict
        self.variables = {}
        self.issued_jits = []
        self.jit_by_runner = {}          # runner id -> its JIT config
        self.jit_failures = 0            # fail this many generate-jitconfig calls with a 500
        self.delete_runner_status = None  # force every runner DELETE to this status
        self.unreachable = False
        self.runner_list_status = None   # force only GET /actions/runners (the list) to this status
        self.queue_down = False          # fail only the GET /actions/runs listing
        self.unlisted_runs = 0           # active runs beyond the one page GET /actions/runs returns
        self.failing_jobs = set()        # run ids whose jobs listing fails
        self.runs = {"queued": [], "in_progress": []}
        self.jobs = {}
        self._ids = itertools.count(5000)

    # -- the transport -------------------------------------------------------------------------
    def __call__(self, method, url, headers, body, timeout):
        req = Request(method, url, headers, body)
        self.requests.append(req)
        if self.unreachable:
            raise OSError("network is unreachable")
        if headers.get("Authorization") != "Bearer " + self.token:
            return self._reply(401, {"message": "Bad credentials"})
        base = "/repos/%s" % self.repo
        if not req.path.startswith(base + "/"):
            return self._reply(404, {"message": "Not Found"})
        route = req.path[len(base):]
        query = urllib.parse.parse_qs(req.query)
        m = None

        if route == "/actions/runners" and method == "GET":
            if self.runner_list_status is not None:
                return self._reply(self.runner_list_status, {"message": "forced"})
            return self._reply(200, {"total_count": len(self.runners), "runners": list(self.runners.values())})
        if route == "/actions/runners/generate-jitconfig" and method == "POST":
            return self._generate_jit(req)
        m = re.match(r"^/actions/runners/([0-9]+)$", route)
        if m:
            rid = int(m.group(1))
            if method == "GET":
                if rid in self.runners:
                    return self._reply(200, self.runners[rid])
                return self._reply(404, {"message": "Not Found"})
            if method == "DELETE":
                if self.delete_runner_status is not None:
                    return self._reply(self.delete_runner_status, {"message": "forced"})
                if rid in self.runners:
                    del self.runners[rid]
                    return self._reply(204, None)
                return self._reply(404, {"message": "Not Found"})
        m = re.match(r"^/actions/variables/([A-Za-z0-9_]+)$", route)
        if m and method == "PATCH":
            if m.group(1) in self.variables:
                self.variables[m.group(1)] = req.json["value"]
                return self._reply(204, None)
            return self._reply(404, {"message": "Not Found"})
        if route == "/actions/variables" and method == "POST":
            if req.json["name"] in self.variables:
                return self._reply(409, {"message": "Already exists"})
            self.variables[req.json["name"]] = req.json["value"]
            return self._reply(201, None)
        if route == "/actions/runs" and method == "GET":
            if self.queue_down:
                return self._reply(500, {"message": "forced"})
            status = (query.get("status") or ["queued"])[0]
            runs = list(self.runs.get(status, []))
            return self._reply(200, {"total_count": len(runs) + self.unlisted_runs, "workflow_runs": runs})
        m = re.match(r"^/actions/runs/([0-9]+)/jobs$", route)
        if m and method == "GET":
            if int(m.group(1)) in self.failing_jobs:
                return self._reply(500, {"message": "forced"})
            return self._reply(200, {"jobs": list(self.jobs.get(int(m.group(1)), []))})
        return self._reply(404, {"message": "Not Found (unmodelled %s %s)" % (method, route)})

    def _reply(self, status, data):
        return status, (b"" if data is None else json.dumps(data).encode("utf-8"))

    def _generate_jit(self, req):
        if self.jit_failures > 0:
            self.jit_failures -= 1
            return self._reply(500, {"message": "boom"})
        body = req.json or {}
        if not body.get("name") or LABEL not in (body.get("labels") or []):
            return self._reply(422, {"message": "name and the %s label are required" % LABEL})
        rid = self.add_runner(body["name"])
        jit = base64.b64encode(os.urandom(96)).decode("ascii")
        self.issued_jits.append(jit)
        self.jit_by_runner[rid] = jit
        return self._reply(201, {"runner": {"id": rid, "name": body["name"]}, "encoded_jit_config": jit})

    # -- test controls -------------------------------------------------------------------------
    def add_runner(self, name, status="offline", busy=False):
        rid = next(self._ids)
        self.runners[rid] = {"id": rid, "name": name, "os": "macOS", "status": status, "busy": busy,
                             "labels": [{"id": 1, "name": LABEL, "type": "custom"}]}
        return rid

    def set_runner(self, rid, **fields):
        self.runners[rid].update(fields)

    def set_queued(self, n, label=LABEL, run_id=1):
        """`n` queued jobs on `label`, all in one queued run (replaces the previous run `run_id`)."""
        self.add_run("queued", run_id, [{"id": run_id * 1000 + i, "status": "queued", "labels": [label]}
                                       for i in range(n)])

    def add_run(self, run_status, run_id, jobs):
        for status in self.runs:
            self.runs[status] = [r for r in self.runs[status] if r["id"] != run_id]
        if jobs:
            self.runs[run_status].append({"id": run_id, "status": run_status})
        self.jobs[run_id] = list(jobs)

    def queue_polls(self):
        """How many times the queue was polled (each poll starts by listing the queued runs)."""
        return len([r for r in self.requests_to("GET", r"/actions/runs$") if "status=queued" in r.query])

    def requests_to(self, method, pattern):
        return [r for r in self.requests if r.method == method and re.search(pattern, r.path)]

    def deleted_runner_ids(self):
        return [int(r.path.rsplit("/", 1)[1]) for r in self.requests_to("DELETE", r"/actions/runners/[0-9]+$")]

    def heartbeat_writes(self):
        return [r for r in self.requests
                if r.method in ("PATCH", "POST") and "/actions/variables" in r.path]


# ---------------------------------------------------------------------------
# The test case every behaviour test builds on
# ---------------------------------------------------------------------------

class HarnessCase(unittest.TestCase):
    """A sandboxed host: fake home, fake $TMPDIR, fake tools, fake GitHub, fake clock.

    `build_world()` (called by setUp, callable again inside a test or sub-test) replaces all of
    them with fresh ones. A test fails if any stub from the PATH bin directory ran.
    """

    @classmethod
    def setUpClass(cls):
        install_stub_bin()
        cls.addClassCleanup(uninstall_stub_bin)

    def setUp(self):
        self.sandbox = tempfile.mkdtemp(prefix="selfhosted-test-")
        self.addCleanup(shutil.rmtree, self.sandbox, ignore_errors=True)
        self._world = 0
        env = mock.patch.dict(os.environ, {"HOME": os.path.join(self.sandbox, "env-home"),
                                           "TMPDIR": os.path.join(self.sandbox, "env-tmp")})
        env.start()
        self.addCleanup(env.stop)
        self.addCleanup(signal.signal, signal.SIGTERM, signal.getsignal(signal.SIGTERM))
        clear_stub_calls()
        self.addCleanup(self._assert_no_real_tool_ran)
        self.build_world()

    def _assert_no_real_tool_ran(self):
        calls = stub_calls()
        clear_stub_calls()
        self.assertEqual(calls, [], "a real host tool was executed during the test")

    def build_world(self):
        self._world += 1
        root = os.path.join(self.sandbox, "w%d" % self._world)
        self.home = os.path.join(root, "home")
        self.tmpdir = os.path.join(root, "tmp")
        self.src_dir = os.path.join(root, "src")
        for d in (self.home, self.tmpdir, self.src_dir):
            os.makedirs(d)
        self.paths = sv.Paths(self.home, self.tmpdir)
        self.clock = FakeClock()
        self.sleep = FakeSleep(self.clock)
        self.fc = FakeCommands()
        self.fg = FakeGitHub()
        self.load5 = 0.5
        self.free_gb = 500.0
        self.sup = None
        self.config = None

    # -- configuration -------------------------------------------------------------------------
    def config_values(self, **over):
        values = {"REPO": REPO, "HOST_ID": HOST, "IMAGE": IMAGE}
        values.update({k: str(v) for k, v in over.items()})
        return values

    def write_config(self, **over):
        values = self.config_values(**over)
        text = "".join("%s=%s\n" % (k, v) for k, v in sorted(values.items()))
        sv.write_private(self.paths.config, text)

    def read_config(self):
        with open(self.paths.config, "r", encoding="utf-8") as f:
            return f.read()

    def touch(self, path, text=""):
        sv.write_private(path, text)

    # -- ctx / supervisor ----------------------------------------------------------------------
    def make_ctx(self, out=None, err=None):
        return sv.Context(
            paths=self.paths, commands=self.fc, transport=self.fg, clock=self.clock, sleep=self.sleep,
            loadavg=lambda: (1.0, self.load5, 1.0),
            disk_usage=lambda _p: Usage(1 << 40, 0, int(self.free_gb * (1 << 30))),
            out=out if out is not None else io.StringIO(),
            err=err if err is not None else io.StringIO(),
            uid=501, src_dir=self.src_dir, renice=False)

    def make_supervisor(self, **over):
        self.write_config(**over)
        self.config = sv.Config(self.config_values(**over))
        ctx = self.make_ctx()
        self.log = ctx.log()
        self.sup = sv.Supervisor(self.config, self.paths, self.fc, ctx.github(self.config), ctx.host(),
                                 self.log, clock=self.clock, sleep=self.sleep, renice=False)
        return self.sup

    def drive(self, ticks, every=15):
        for _ in range(ticks):
            self.sup.tick()
            self.clock.advance(every)

    def run_cli(self, *argv):
        """runnerctl's main() against the fakes; returns the exit code (argparse's SystemExit too)."""
        self.last_out = io.StringIO()
        self.last_err = io.StringIO()
        ctx = self.make_ctx(out=self.last_out, err=self.last_err)
        stray_out, stray_err = io.StringIO(), io.StringIO()
        try:
            with redirect_stdout(stray_out), redirect_stderr(stray_err):
                code = load_runnerctl().main(list(argv), ctx)
        except SystemExit as exc:
            code = exc.code
        self.last_out_text = self.last_out.getvalue() + stray_out.getvalue()
        self.last_err_text = self.last_err.getvalue() + stray_err.getvalue()
        return code

    # -- observations --------------------------------------------------------------------------
    def log_text(self):
        text = ""
        for path in (self.paths.log + ".1", self.paths.log):
            if os.path.exists(path):
                with open(path, "r", encoding="utf-8") as f:
                    text += f.read()
        return text

    def sandbox_files(self):
        for base, _dirs, files in os.walk(self.sandbox):
            for name in files:
                yield os.path.join(base, name)

    def jit_dir(self, vm):
        return os.path.join(self.paths.jit_root, vm)

    def mode(self, path):
        return os.stat(path).st_mode & 0o777

    def start_one(self, **over):
        """SLOTS=1 supervisor with exactly one VM started; the queue is drained afterwards so no
        second VM starts. Returns (vm name, runner id, process)."""
        over.setdefault("SLOTS", "1")
        self.make_supervisor(**over)
        self.fg.set_queued(1)
        self.sup.tick()
        self.assertEqual(len(self.fc.spawned), 1, "the first tick should have started one VM")
        self.fg.set_queued(0)
        proc = self.fc.spawned[0]
        self.assertEqual(len(self.fg.runners), 1)
        rid = list(self.fg.runners)[0]
        return proc.vm, rid, proc
