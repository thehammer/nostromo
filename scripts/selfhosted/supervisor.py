"""Host side of the self-hosted macOS pool: one throwaway Tart VM per GitHub Actions job.

Imported by `runnerctl` (the operator's command and the LaunchAgent's entry point). Design and
security model: docs/self-hosted-runners.md. In short, for each slot (at most two per host,
Apple's licence):

1. Start nothing while paused, stopped, under memory pressure, over LOAD_MAX or below
   MIN_FREE_GB; otherwise, when GitHub has shown more queued jobs on the label than idle pool
   runners (this host's and the others') for START_DELAY_S (or WARM=1), clone IMAGE (APFS
   copy-on-write) and size it with `tart set`.
2. Ask GitHub for a single-use just-in-time runner config and write it to a 0600 file in a 0700
   directory under $TMPDIR. Nothing else that registers a runner ever reaches the VM.
3. `tart run --no-graphics [--net-softnet] --dir=jit:<dir>:ro <vm>`.
4. Delete the config file once the runner is online, or after 120 s.
5. When the VM exits, or after MAX_JOB_MINUTES, or after IDLE_TIMEOUT_MIN with no job: stop and
   delete the VM, delete the runner registration, remove the directory. After MAX_START_FAILURES
   VMs in a row whose runner never came online, pause the pool until `runnerctl resume`.
6. Every 60 s, write the heartbeat variable `SELF_HOSTED_MACOS_HB_<HOST_ID>` =
   `"<epoch> <slots that may start now> <own VMs running a job> <jobs queued on the label>"`, without
   the last one when the whole queue was not read in the last 120 s; the `changes` job routes to the pool
   only while it is fresh and its slots are non-zero, and takes its busy count from the last two.

The personal access token is read from the login Keychain and only ever goes into an HTTP
Authorization header: never argv, a file, the environment or the log. Every external tool runs
through one injectable `Commands` object, so the tests never run a real one.

Standard library only; Python 3.9 (the host's /usr/bin/python3).
"""

import json
import os
import re
import secrets
import shutil
import signal
import subprocess
import sys
import time
import urllib.error
import urllib.request

LABEL = "nostromo-macos-vm"
MAX_SLOTS = 2
RUN_PREFIX = "nostromo-ci-run-"
# `selftest` / `image verify` clones: a prefix prune never touches (not RUN_PREFIX, not IMAGE_PREFIX).
VERIFY_PREFIX = "nostromo-ci-verify-"
IMAGE_PREFIX = "nostromo-ci-xcode-"
AGENT_LABEL = "dev.nostromo.ci-runner-supervisor"
HEARTBEAT_PREFIX = "SELF_HOSTED_MACOS_HB_"
STOPPED_HEARTBEAT = "0 0"
API = "https://api.github.com"
JIT_ONLINE_GRACE_S = 120
HEARTBEAT_EVERY_S = 60
PRUNE_EVERY_S = 3600
POLL_EVERY_S = 15
# Queued-job polling costs 2 + (active runs) API calls. The next poll is delayed so that cost stays
# under this many calls an hour (GitHub allows 5,000; the heartbeat and runner-status polls use ~600).
QUEUE_API_BUDGET_PER_HOUR = 3000
# The heartbeat carries the queue's length only while the last successful poll is at most this old.
QUEUE_FRESH_S = 120
# What the heartbeat format holds (trust.py `_HEARTBEAT`); a longer number would invalidate it.
MAX_QUEUED_REPORTED = 99999
# Failed starts in a row after which the host pauses itself instead of advertising slots.
MAX_START_FAILURES = 3
AUTO_PAUSE_PREFIX = "auto:"
LOG_MAX_BYTES = 10 * 1024 * 1024
TART_CACHE_MAX_AGE_DAYS = 7
# Repo-level runner group "Default".
RUNNER_GROUP_ID = 1

DEFAULTS = {
    "REPO": "",
    "HOST_ID": "",
    "IMAGE": "",
    "SLOTS": "2",
    "VM_CPU": "4",
    "VM_MEMORY_MB": "8192",
    "VM_DISPLAY": "1920x1080",
    "NET": "softnet",
    "WARM": "0",
    "IDLE_TIMEOUT_MIN": "10",
    "MAX_JOB_MINUTES": "90",
    "LOAD_MAX": "8",
    "MIN_FREE_GB": "40",
    "START_DELAY_S": "0",
    "KEYCHAIN_SERVICE": "nostromo-ci-runner",
}

_REPO = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$")
_HOST_ID = re.compile(r"^[A-Z0-9_]{1,32}$")
_IMAGE = re.compile(r"^%s[A-Za-z0-9._-]+$" % re.escape(IMAGE_PREFIX))
_DISPLAY = re.compile(r"^[0-9]{3,5}x[0-9]{3,5}$")
_SERVICE = re.compile(r"^[A-Za-z0-9._-]{1,64}$")
_IMAGE_DATE = re.compile(r"-([0-9]{8})$")
# "<HOST_ID>-s<slot>-<8 hex>": the runner name `start_vm` gives every VM of every host in the pool.
_RUNNER_NAME = re.compile(r"^[A-Z0-9_]{1,32}-s[12]-[0-9a-f]{8}$")


# ---------------------------------------------------------------------------
# Configuration
# ---------------------------------------------------------------------------

class ConfigError(ValueError):
    pass


def parse_env_text(text):
    """KEY=VALUE lines; blanks and `#` comments ignored; no shell expansion."""
    values = {}
    for n, line in enumerate(text.splitlines(), 1):
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        key, sep, value = line.partition("=")
        if not sep or not re.match(r"^[A-Z][A-Z0-9_]*$", key.strip()):
            raise ConfigError("line %d is not KEY=VALUE" % n)
        values[key.strip()] = value.strip().strip('"').strip("'")
    return values


def _int(values, key, low, high):
    raw = values.get(key, "")
    if not re.match(r"^[0-9]+$", raw):
        raise ConfigError("%s=%r is not a whole number" % (key, raw))
    n = int(raw)
    if not low <= n <= high:
        raise ConfigError("%s=%d is outside %d-%d" % (key, n, low, high))
    return n


class Config:
    """A validated config.env. SLOTS above 2 is always rejected (Apple's licence)."""

    def __init__(self, values):
        merged = dict(DEFAULTS)
        merged.update(values)
        unknown = sorted(set(values) - set(DEFAULTS))
        if unknown:
            raise ConfigError("unknown setting(s): %s" % ", ".join(unknown))
        self.values = merged
        self.repo = merged["REPO"]
        self.host_id = merged["HOST_ID"]
        self.image = merged["IMAGE"]
        if not _REPO.match(self.repo):
            raise ConfigError("REPO=%r is not OWNER/NAME" % self.repo)
        if not _HOST_ID.match(self.host_id):
            raise ConfigError("HOST_ID=%r must be 1-32 of A-Z, 0-9, _ (e.g. MINI1)" % self.host_id)
        if not _IMAGE.match(self.image):
            raise ConfigError("IMAGE=%r must start with %s" % (self.image, IMAGE_PREFIX))
        slots = merged.get("SLOTS", "")
        if re.match(r"^[0-9]+$", slots) and int(slots) > MAX_SLOTS:
            raise ConfigError("SLOTS=%s: at most %d VMs per host (Apple's macOS licence)" % (slots, MAX_SLOTS))
        self.slots = _int(merged, "SLOTS", 1, MAX_SLOTS)
        self.vm_cpu = _int(merged, "VM_CPU", 1, 64)
        self.vm_memory_mb = _int(merged, "VM_MEMORY_MB", 2048, 262144)
        self.vm_display = merged["VM_DISPLAY"]
        if not _DISPLAY.match(self.vm_display):
            raise ConfigError("VM_DISPLAY=%r is not WIDTHxHEIGHT" % self.vm_display)
        self.net = merged["NET"]
        if self.net not in ("softnet", "nat"):
            raise ConfigError("NET=%r must be softnet or nat" % self.net)
        self.warm = _int(merged, "WARM", 0, 1) == 1
        self.idle_timeout_s = 60 * _int(merged, "IDLE_TIMEOUT_MIN", 1, 1440)
        self.max_job_s = 60 * _int(merged, "MAX_JOB_MINUTES", 5, 1440)
        self.load_max = _int(merged, "LOAD_MAX", 1, 1000)
        self.min_free_gb = _int(merged, "MIN_FREE_GB", 1, 100000)
        self.start_delay_s = _int(merged, "START_DELAY_S", 0, 600)
        self.keychain_service = merged["KEYCHAIN_SERVICE"]
        if not _SERVICE.match(self.keychain_service):
            raise ConfigError("KEYCHAIN_SERVICE=%r is not a plain name" % self.keychain_service)

    @property
    def heartbeat_var(self):
        return HEARTBEAT_PREFIX + self.host_id

    @property
    def runner_prefix(self):
        return "%s-s" % self.host_id

    def to_text(self):
        lines = ["# nostromo-ci-runner (docs/self-hosted-runners.md). KEY=VALUE, no shell expansion."]
        lines += ["%s=%s" % (k, self.values[k]) for k in DEFAULTS]
        return "\n".join(lines) + "\n"


def load_config(path):
    try:
        with open(path, "r", encoding="utf-8") as f:
            return Config(parse_env_text(f.read()))
    except OSError as exc:
        raise ConfigError("cannot read %s (%s); run `runnerctl init`" % (path, exc.strerror))


def write_private(path, text):
    """Write `text` to `path` as 0600, in a 0700 directory, replacing it atomically."""
    directory = os.path.dirname(path)
    os.makedirs(directory, mode=0o700, exist_ok=True)
    os.chmod(directory, 0o700)
    tmp = "%s.tmp-%s" % (path, secrets.token_hex(4))
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            f.write(text)
        os.chmod(tmp, 0o600)
        os.replace(tmp, path)
    finally:
        if os.path.exists(tmp):
            os.unlink(tmp)


class Paths:
    """Every file the pool touches on the host, under one home and one temp directory."""

    def __init__(self, home, tmpdir):
        self.home = home
        self.config_dir = os.path.join(home, ".config", "nostromo-ci-runner")
        self.config = os.path.join(self.config_dir, "config.env")
        self.pause_flag = os.path.join(self.config_dir, "paused")
        self.stop_flag = os.path.join(self.config_dir, "stopped")
        self.state = os.path.join(self.config_dir, "state.json")
        self.log_dir = os.path.join(home, "Library", "Logs", "nostromo-ci-runner")
        self.log = os.path.join(self.log_dir, "supervisor.log")
        self.jit_root = os.path.join(tmpdir, "nostromo-ci")
        self.agent_plist = os.path.join(home, "Library", "LaunchAgents", AGENT_LABEL + ".plist")

    @classmethod
    def default(cls, environ=None):
        environ = os.environ if environ is None else environ
        home = environ.get("HOME") or os.path.expanduser("~")
        return cls(home, environ.get("TMPDIR") or "/tmp")


# ---------------------------------------------------------------------------
# Log with redaction
# ---------------------------------------------------------------------------

_SECRET_PATTERNS = (
    re.compile(r"github_pat_[A-Za-z0-9_]{20,}"),
    re.compile(r"\bgh[pousr]_[A-Za-z0-9]{20,}"),
    # An encoded JIT runner config is a long base64 blob.
    re.compile(r"[A-Za-z0-9+/]{80,}={0,2}"),
)
REDACTED = "[redacted]"


def redact(text, secret_values=()):
    for value in secret_values:
        if value:
            text = text.replace(value, REDACTED)
    for pattern in _SECRET_PATTERNS:
        text = pattern.sub(REDACTED, text)
    return text


class Log:
    """Append-only log that redacts every registered secret and anything shaped like a token or a
    JIT config, rotating to `<log>.1` at 10 MB."""

    def __init__(self, path, clock=time.time, max_bytes=LOG_MAX_BYTES, echo=None):
        self.path = path
        self.clock = clock
        self.max_bytes = max_bytes
        self.echo = echo
        self._secrets = []

    def add_secret(self, value):
        if value and value not in self._secrets:
            self._secrets.append(value)

    def redact(self, text):
        return redact(text, self._secrets)

    def __call__(self, message):
        line = "%s %s\n" % (time.strftime("%Y-%m-%dT%H:%M:%S", time.localtime(self.clock())),
                            self.redact(str(message)))
        os.makedirs(os.path.dirname(self.path), mode=0o700, exist_ok=True)
        try:
            if os.path.getsize(self.path) + len(line) > self.max_bytes:
                os.replace(self.path, self.path + ".1")
        except OSError:
            pass
        with open(self.path, "a", encoding="utf-8") as f:
            f.write(line)
        if self.echo is not None:
            self.echo.write(line)


# ---------------------------------------------------------------------------
# Commands: the only place a host tool runs
# ---------------------------------------------------------------------------

class Result:
    def __init__(self, code, stdout="", stderr=""):
        self.code = code
        self.stdout = stdout
        self.stderr = stderr

    @property
    def ok(self):
        return self.code == 0


_SECRET_ENV = re.compile(r"TOKEN|SECRET|PASSWORD|JIT|^GH_|^GITHUB_", re.I)


def child_env(environ=None):
    """The environment for every child: the caller's, minus anything that could hold a credential."""
    environ = os.environ if environ is None else environ
    return {k: v for k, v in environ.items() if not _SECRET_ENV.search(k)}


class Commands:
    """Runs host tools with a scrubbed environment. Tests replace it with a fake."""

    def run(self, argv, timeout=120):
        try:
            p = subprocess.run(argv, stdin=subprocess.DEVNULL, capture_output=True, text=True,
                               timeout=timeout, env=child_env())
        except FileNotFoundError:
            return Result(127, "", "%s: not found" % argv[0])
        except subprocess.TimeoutExpired:
            return Result(124, "", "%s: timed out after %ss" % (argv[0], timeout))
        return Result(p.returncode, p.stdout, p.stderr)

    def spawn(self, argv, log_path):
        """Start a long-running process (a VM); returns an object with poll(), terminate(), kill()."""
        os.makedirs(os.path.dirname(log_path), mode=0o700, exist_ok=True)
        out = open(log_path, "ab")
        try:
            return subprocess.Popen(argv, stdin=subprocess.DEVNULL, stdout=out, stderr=out, env=child_env())
        finally:
            out.close()

    def which(self, name):
        return shutil.which(name)


def read_token(commands, service):
    """The PAT from the login Keychain (`security find-generic-password -s <service> -a github -w`)."""
    r = commands.run(["security", "find-generic-password", "-s", service, "-a", "github", "-w"], timeout=30)
    token = r.stdout.strip() if r.ok else ""
    if not token:
        raise RuntimeError("no token in the login Keychain under service %r, account 'github' "
                           "(docs/self-hosted-runners.md, Human steps: Token)" % service)
    return token


# ---------------------------------------------------------------------------
# GitHub API
# ---------------------------------------------------------------------------

class ApiError(Exception):
    def __init__(self, status, message):
        Exception.__init__(self, "HTTP %s: %s" % (status, message))
        self.status = status


def urllib_transport(method, url, headers, body, timeout):
    """(status, body bytes); HTTP errors are returned, network errors raise."""
    req = urllib.request.Request(url, method=method, headers=headers, data=body)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as exc:
        return exc.code, exc.read() if exc.fp else b""


class GitHub:
    """The few repo-level endpoints the pool needs. The token goes only into the header."""

    def __init__(self, repo, token, transport=urllib_transport, base=API):
        self.repo = repo
        self.token = token
        self.transport = transport
        self.base = base
        self.last_queue_calls = 0
        self.queue_complete = True

    def call(self, method, path, body=None, ok=(200, 201, 204)):
        headers = {
            "Accept": "application/vnd.github+json",
            "Authorization": "Bearer " + self.token,
            "X-GitHub-Api-Version": "2022-11-28",
        }
        data = None
        if body is not None:
            data = json.dumps(body).encode("utf-8")
            headers["Content-Type"] = "application/json"
        status, raw = self.transport(method, self.base + path, headers, data, 30)
        if status not in ok:
            raise ApiError(status, "%s %s" % (method, path.split("?")[0]))
        if not raw:
            return status, None
        try:
            return status, json.loads(raw)
        except ValueError:
            raise ApiError(status, "%s %s returned non-JSON" % (method, path.split("?")[0]))

    def _r(self, suffix):
        return "/repos/%s%s" % (self.repo, suffix)

    def list_runners(self):
        _s, data = self.call("GET", self._r("/actions/runners?per_page=100"))
        return list((data or {}).get("runners") or [])

    def runner(self, runner_id):
        """The runner, or None once it is gone (an ephemeral runner removes itself after its job)."""
        status, data = self.call("GET", self._r("/actions/runners/%d" % int(runner_id)), ok=(200, 404))
        return None if status == 404 else data

    def delete_runner(self, runner_id):
        """True when it was deleted now, False when it was already gone."""
        status, _ = self.call("DELETE", self._r("/actions/runners/%d" % int(runner_id)), ok=(204, 404))
        return status == 204

    def jitconfig(self, name):
        """(runner id, encoded JIT config) for a new single-use runner on the label."""
        _s, data = self.call("POST", self._r("/actions/runners/generate-jitconfig"), body={
            "name": name,
            "runner_group_id": RUNNER_GROUP_ID,
            "labels": [LABEL],
            "work_folder": "_work",
        })
        try:
            return int(data["runner"]["id"]), str(data["encoded_jit_config"])
        except (KeyError, TypeError, ValueError):
            raise ApiError(201, "generate-jitconfig returned no runner")

    def set_variable(self, name, value):
        status, _ = self.call("PATCH", self._r("/actions/variables/%s" % name),
                              body={"name": name, "value": value}, ok=(204, 404))
        if status == 404:
            self.call("POST", self._r("/actions/variables"), body={"name": name, "value": value})

    def queued_jobs(self, label=LABEL):
        """Queued jobs on `label` across queued and in-progress runs (latest attempt). `queue_complete`
        says whether that was every such run: GitHub lists the newest 50 of each kind."""
        count = 0
        seen = set()
        self.last_queue_calls = 0
        complete = True
        for status in ("queued", "in_progress"):
            self.last_queue_calls += 1
            _s, data = self.call("GET", self._r("/actions/runs?status=%s&per_page=50" % status))
            runs = (data or {}).get("workflow_runs") or []
            complete = complete and int((data or {}).get("total_count") or 0) <= len(runs)
            for run in runs:
                run_id = int(run["id"])
                if run_id in seen:
                    continue
                seen.add(run_id)
                self.last_queue_calls += 1
                _s, jobs = self.call("GET", self._r("/actions/runs/%d/jobs?filter=latest&per_page=100" % run_id))
                count += sum(1 for j in (jobs or {}).get("jobs") or []
                             if j.get("status") == "queued" and label in (j.get("labels") or ()))
        self.queue_complete = complete
        return count


# ---------------------------------------------------------------------------
# Host facts and guards
# ---------------------------------------------------------------------------

class Host:
    """Facts about the Mac that decide whether a new VM may start. Injectable for tests."""

    def __init__(self, commands, loadavg=os.getloadavg, disk_usage=shutil.disk_usage, home=None):
        self.commands = commands
        self._loadavg = loadavg
        self._disk_usage = disk_usage
        self.home = home or os.path.expanduser("~")

    def memory_pressure_normal(self):
        """kern.memorystatus_vm_pressure_level: 1 normal, 2 warn, 4 critical. Unknown is not normal."""
        r = self.commands.run(["sysctl", "-n", "kern.memorystatus_vm_pressure_level"], timeout=10)
        return r.ok and r.stdout.strip() == "1"

    def load5(self):
        return float(self._loadavg()[1])

    def free_gb(self):
        return self._disk_usage(self.home).free / float(1 << 30)


def start_blocker(config, paths, host):
    """None when a new VM may start now, else the reason it may not. Running VMs are never touched."""
    if os.path.exists(paths.stop_flag):
        return "stopped (runnerctl stop)"
    if os.path.exists(paths.pause_flag):
        return "paused (runnerctl pause)"
    try:
        if not host.memory_pressure_normal():
            return "memory pressure is not normal"
        load = host.load5()
        if load > config.load_max:
            return "5-minute load %.1f is over LOAD_MAX %d" % (load, config.load_max)
        free = host.free_gb()
        if free < config.min_free_gb:
            return "free disk %.0f GB is below MIN_FREE_GB %d" % (free, config.min_free_gb)
    except Exception as exc:  # noqa: BLE001 - an unreadable fact blocks starts
        return "host check failed (%s)" % type(exc).__name__
    return None


# ---------------------------------------------------------------------------
# Tart
# ---------------------------------------------------------------------------

class Tart:
    def __init__(self, commands):
        self.commands = commands

    def _ok(self, argv, timeout=600):
        r = self.commands.run(["tart"] + argv, timeout=timeout)
        if not r.ok:
            raise RuntimeError("tart %s failed (%s): %s" % (argv[0], r.code, r.stderr.strip()[:200]))
        return r

    def local_vms(self):
        r = self._ok(["list", "--source", "local", "--quiet"], timeout=60)
        return [line.strip() for line in r.stdout.splitlines() if line.strip()]

    def running_vms(self):
        """Names of the local VMs whose process is running (`tart list --format json`)."""
        r = self._ok(["list", "--source", "local", "--format", "json"], timeout=60)
        try:
            rows = json.loads(r.stdout or "[]")
            return {str(row["Name"]) for row in rows if row.get("Running") or row.get("State") == "running"}
        except (ValueError, TypeError, KeyError, AttributeError):
            raise RuntimeError("tart list --format json returned something unexpected")

    def clone(self, source, name):
        self._ok(["clone", source, name], timeout=1800)

    def configure(self, name, cpu, memory_mb, display):
        self._ok(["set", name, "--cpu", str(cpu), "--memory", str(memory_mb), "--display", display], timeout=60)

    def run_argv(self, name, net, dirs=()):
        """Headless, no clipboard sharing with the host (the guest agent in the base images would
        otherwise sync the operator's clipboard into a CI VM), softnet unless NET=nat, and each
        shared directory read-only."""
        argv = ["tart", "run", "--no-graphics", "--no-clipboard"]
        if net == "softnet":
            argv.append("--net-softnet")
        argv += ["--dir=%s:%s:ro" % (tag, path) for tag, path in dirs]
        return argv + [name]

    def stop(self, name):
        return self.commands.run(["tart", "stop", name, "--timeout", "30"], timeout=90).ok

    def delete(self, name):
        return self.commands.run(["tart", "delete", name], timeout=300).ok

    def prune_caches(self):
        return self.commands.run(["tart", "prune", "--entries=caches",
                                  "--older-than=%d" % TART_CACHE_MAX_AGE_DAYS], timeout=900).ok


def images_to_delete(names, keep_image):
    """`nostromo-ci-xcode-*` images other than `keep_image` and the newest previous one (by the
    trailing yyyymmdd, then name). Never anything without the prefix."""
    images = [n for n in names if n.startswith(IMAGE_PREFIX) and n != keep_image]

    def key(n):
        m = _IMAGE_DATE.search(n)
        return (m.group(1) if m else "", n)

    images.sort(key=key)
    return images[:-1]


def prune(tart, config, live_vms, log):
    """Delete orphan run VMs (not in `live_vms`), old images and old Tart caches. Returns the names
    deleted. Never deletes IMAGE, the newest previous image or anything without the prefix."""
    deleted = []
    names = tart.local_vms()
    for name in names:
        if name.startswith(RUN_PREFIX) and name not in live_vms:
            tart.stop(name)
            if tart.delete(name):
                deleted.append(name)
                log("prune: deleted orphan VM %s" % name)
    for name in images_to_delete(names, config.image):
        if tart.delete(name):
            deleted.append(name)
            log("prune: deleted old image %s" % name)
    tart.prune_caches()
    return deleted


def prune_jit_dirs(jit_root, live_vms, log):
    """Remove `<jit_root>/nostromo-ci-run-*` folders of VMs that are not live (left by a crash)."""
    removed = []
    try:
        entries = sorted(os.listdir(jit_root))
    except OSError:
        return removed
    for entry in entries:
        if entry.startswith(RUN_PREFIX) and entry not in live_vms:
            shutil.rmtree(os.path.join(jit_root, entry), ignore_errors=True)
            removed.append(entry)
            log("prune: removed orphan JIT folder %s" % entry)
    return removed


def prune_registrations(github, config, live_runner_ids, log):
    """Delete this host's leftover runner registrations (name `<HOST_ID>-s…`, not live)."""
    deleted = []
    for runner in github.list_runners():
        name = str(runner.get("name") or "")
        rid = runner.get("id")
        if name.startswith(config.runner_prefix) and rid not in live_runner_ids and not runner.get("busy"):
            if github.delete_runner(rid):
                deleted.append(rid)
                log("prune: deleted leftover runner registration %s" % name)
    return deleted


# ---------------------------------------------------------------------------
# The supervisor
# ---------------------------------------------------------------------------

class Vm:
    def __init__(self, slot, name, runner_name, started):
        self.slot = slot
        self.name = name
        self.runner_name = runner_name
        self.started = started
        self.runner_id = None
        self.process = None
        self.jit_dir = None
        self.jit_file = None
        self.online_seen = False
        self.busy_seen = False


class Supervisor:
    """The slot loop. `tick()` is one pass and is what the tests drive with a fake clock."""

    def __init__(self, config, paths, commands, github, host, log, clock=time.time,
                 sleep=time.sleep, renice=True):
        self.config = config
        self.paths = paths
        self.commands = commands
        self.github = github
        self.host = host
        self.log = log
        self.clock = clock
        self.sleep = sleep
        self.renice = renice
        self.tart = Tart(commands)
        self.vms = {}
        self.last_heartbeat = None
        self.last_prune = None
        self.last_capacity = None
        self.next_queue_poll = None
        self.queued = 0
        self.last_queue_poll = None  # the last successful one, which read `queued`
        self.wanted_since = None  # since when queued jobs have been without a runner to take them
        self.start_failures = 0  # in a row
        self.exit_requested = False
        log.add_secret(github.token)

    # -- capacity and heartbeat -------------------------------------------------------------------
    def capacity(self):
        """Slots that may start now: SLOTS, or 0 while stopped, paused or guarded."""
        return 0 if start_blocker(self.config, self.paths, self.host) else self.config.slots

    def heartbeat_value(self):
        if os.path.exists(self.paths.stop_flag):
            return STOPPED_HEARTBEAT
        now = self.clock()
        # The running count is this host's own, so it is known even when the queue is not.
        value = "%d %d %d" % (int(now), self.capacity(), self._running())
        if self.last_queue_poll is None or now - self.last_queue_poll > QUEUE_FRESH_S:
            return value
        if not self.github.queue_complete:  # an undercount would hide a saturated pool
            return value
        return "%s %d" % (value, min(self.queued, MAX_QUEUED_REPORTED))

    def _running(self):
        return sum(1 for vm in self.vms.values() if vm.busy_seen)

    def heartbeat(self, value=None):
        value = self.heartbeat_value() if value is None else value
        try:
            self.github.set_variable(self.config.heartbeat_var, value)
            self.last_heartbeat = self.clock()
        except Exception as exc:  # noqa: BLE001 - retried next tick
            self.log("heartbeat failed: %s" % exc)
        return value

    # -- one pass ------------------------------------------------------------------------------
    def tick(self):
        now = self.clock()
        stop = self._stop_mode()
        for vm in list(self.vms.values()):
            self._check(vm, now, stop)
        if self.last_prune is None or now - self.last_prune >= PRUNE_EVERY_S:
            self.prune()
        if stop is None:
            self._start_needed()
        if self._due(self.last_heartbeat):
            if stop is None and self._due(self.last_queue_poll):
                self._poll_queue()  # no slot was free, so `_start_needed` did not
            self.heartbeat()
        self._write_state()
        if stop is not None and not self.vms:
            self.exit_requested = True

    def _due(self, last):
        return last is None or self.clock() - last >= HEARTBEAT_EVERY_S

    def _poll_queue(self):
        """Read the pool-wide queue length into `queued`, unless the hourly budget says to wait.
        True when it was read now."""
        if self.next_queue_poll is not None and self.clock() < self.next_queue_poll:
            return False
        try:
            self.queued = self.github.queued_jobs(LABEL)
        except Exception as exc:  # noqa: BLE001
            self.log("could not read queued jobs: %s" % exc)
            return False
        finally:
            self.next_queue_poll = self.clock() + self.github.last_queue_calls * 3600.0 / QUEUE_API_BUDGET_PER_HOUR
        self.last_queue_poll = self.clock()
        return True

    def _stop_mode(self):
        if not os.path.exists(self.paths.stop_flag):
            return None
        try:
            with open(self.paths.stop_flag, "r", encoding="utf-8") as f:
                return "now" if f.read().strip() == "now" else "drain"
        except OSError:
            return "drain"

    def _check(self, vm, now, stop):
        reason = self._end_reason(vm, now, stop)
        if reason:
            self.teardown(vm, reason)
            self._count_start(vm, reason)
            return
        age = now - vm.started
        status_read, runner = self._runner_status(vm)
        if runner is not None and runner.get("busy"):
            vm.busy_seen = True
        online = runner is not None and runner.get("status") == "online"
        if online and not vm.online_seen:  # only the first time: a long job must not hide failures beside it
            vm.online_seen = True
            self.start_failures = 0
        if vm.jit_file is not None and (online or age >= JIT_ONLINE_GRACE_S):
            self._remove_jit_file(vm)
        idle_limit = not self.config.warm or stop is not None
        # Only with a status actually read: during a GitHub outage a job may be running unseen.
        if status_read and idle_limit and not vm.busy_seen and age >= self.config.idle_timeout_s:
            reason = "no job within IDLE_TIMEOUT_MIN"
            self.teardown(vm, reason)
            self._count_start(vm, reason)

    def _count_start(self, vm, reason):
        """After a VM is gone: count it as a failed start unless its runner was ever online (or the
        host is stopping), and pause the pool after MAX_START_FAILURES in a row. Otherwise a host that
        cannot start a VM keeps advertising slots, and the jobs routed to it wait for a runner that
        never comes."""
        if vm.online_seen or self.exit_requested or self._stop_mode() is not None:
            return
        self.start_failures += 1
        if self.start_failures < MAX_START_FAILURES or os.path.exists(self.paths.pause_flag):
            return
        why = " ".join(self.log.redact(reason).split())[:200]
        text = "%s %d VM starts failed in a row (%s); run runnerctl selftest, then runnerctl resume" % (
            AUTO_PAUSE_PREFIX, self.start_failures, why)
        self.log("pausing the pool: %s" % text)
        try:
            write_private(self.paths.pause_flag, text + "\n")
        except OSError as exc:
            self.log("could not write the pause flag: %s" % exc.strerror)
            return
        self.start_failures = 0
        self.heartbeat()

    def _end_reason(self, vm, now, stop):
        """Why this VM must go now (it exited, was stopped or ran too long), else None."""
        code = vm.process.poll() if vm.process is not None else 0
        if code is not None:
            return "VM exited (%s)" % code
        if stop == "now":
            return "runnerctl stop --now"
        if now - vm.started >= self.config.max_job_s:
            return "MAX_JOB_MINUTES reached"
        return None

    def _runner_status(self, vm):
        """(read, runner): `read` is False when the call failed; runner is None once it is gone."""
        try:
            return True, self.github.runner(vm.runner_id)
        except Exception as exc:  # noqa: BLE001
            self.log("%s: runner status unknown (%s)" % (vm.name, exc))
            return False, None

    def _free_slots(self):
        return [s for s in range(1, self.config.slots + 1) if s not in self.vms]

    def _idle_elsewhere(self):
        """How many online, idle pool runners are not this supervisor's: each takes one queued job."""
        own = {vm.runner_name for vm in self.vms.values()}
        return sum(1 for r in self.github.list_runners()
                   if r.get("status") == "online" and not r.get("busy")
                   and _RUNNER_NAME.match(str(r.get("name") or "")) and r.get("name") not in own)

    def _unserved_jobs(self):
        """How many queued jobs no idle pool runner will take, once there have been some for
        START_DELAY_S; 0 before that, and whenever GitHub was not or could not be asked."""
        if not self._poll_queue():
            return 0
        wanted = self.queued - sum(1 for vm in self.vms.values() if not vm.busy_seen)
        if wanted > 0:
            try:
                wanted -= self._idle_elsewhere()
            except Exception as exc:  # noqa: BLE001 - another host may have the job covered
                self.log("could not list the pool's runners, starting nothing: %s" % exc)
                return 0
        if wanted <= 0:
            self.wanted_since = None
            return 0
        if self.wanted_since is None:
            self.wanted_since = self.clock()
        return wanted if self.clock() - self.wanted_since >= self.config.start_delay_s else 0

    def _start_needed(self):
        free = self._free_slots()
        if not free or start_blocker(self.config, self.paths, self.host):
            self.wanted_since = None
            return
        wanted = len(free) if self.config.warm else self._unserved_jobs()
        for slot in free[:wanted]:
            if start_blocker(self.config, self.paths, self.host):
                return
            self.start_vm(slot)

    # -- one VM -------------------------------------------------------------------------------
    def start_vm(self, slot):
        runner_name = "%s-s%d-%s" % (self.config.host_id, slot, secrets.token_hex(4))
        vm = Vm(slot, RUN_PREFIX + runner_name, runner_name, self.clock())
        self.vms[slot] = vm
        self._write_state()  # recorded before the clone, so `runnerctl prune` never sees an orphan
        try:
            self._launch(vm)
            self.log("slot %d: started %s (runner %s)" % (slot, vm.name, runner_name))
            if self.renice:
                self._renice_vms()
        except Exception as exc:  # noqa: BLE001 - never leave a half-started VM
            self.log("slot %d: start failed: %s" % (slot, exc))
            self.teardown(vm, "start failed")
            self._count_start(vm, "start failed: %s" % exc)
            return None
        return vm

    def _launch(self, vm):
        """Clone and size the VM, register its single-use runner, hand it the JIT config, boot it."""
        config = self.config
        self.tart.clone(config.image, vm.name)
        self.tart.configure(vm.name, config.vm_cpu, config.vm_memory_mb, config.vm_display)
        vm.runner_id, jit = self.github.jitconfig(vm.runner_name)
        self.log.add_secret(jit)
        self._write_jit(vm, jit)
        del jit
        argv = self.tart.run_argv(vm.name, config.net, [("jit", vm.jit_dir)])
        vm.process = self.commands.spawn(argv, os.path.join(self.paths.log_dir, "vm-%s.log" % vm.name))
        vm.started = self.clock()

    def _write_jit(self, vm, jit):
        os.makedirs(self.paths.jit_root, mode=0o700, exist_ok=True)
        os.chmod(self.paths.jit_root, 0o700)
        vm.jit_dir = os.path.join(self.paths.jit_root, vm.name)
        os.mkdir(vm.jit_dir, 0o700)
        os.chmod(vm.jit_dir, 0o700)
        vm.jit_file = os.path.join(vm.jit_dir, "jit")
        fd = os.open(vm.jit_file, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            f.write(jit)
        os.chmod(vm.jit_file, 0o600)

    def _remove_jit_file(self, vm):
        try:
            os.unlink(vm.jit_file)
        except FileNotFoundError:
            pass
        except OSError as exc:
            self.log("%s: could not delete the JIT file (%s)" % (vm.name, exc.strerror))
            return
        vm.jit_file = None

    def _renice_vms(self):
        """Best effort, unverified: the VM runs in a Virtualization XPC process launchd spawns, not as
        a child of tart. The reliable levers are VM_CPU, SLOTS and the guards."""
        r = self.commands.run(["pgrep", "-f", "com.apple.Virtualization.VirtualMachine"], timeout=10)
        for pid in r.stdout.split() if r.ok else ():
            if pid.isdigit():
                self.commands.run(["renice", "-n", "5", "-p", pid], timeout=10)

    def teardown(self, vm, reason):
        """Stop and delete the VM, delete its registration, remove its directory. Every step runs
        even when an earlier one failed."""
        self.log("slot %d: tearing down %s: %s" % (vm.slot, vm.name, reason))
        try:
            if vm.process is not None and vm.process.poll() is None:
                self.tart.stop(vm.name)
                if vm.process.poll() is None:
                    vm.process.terminate()
        except Exception as exc:  # noqa: BLE001
            self.log("%s: stop failed: %s" % (vm.name, exc))
        try:
            if not self.tart.delete(vm.name):
                self.log("%s: tart delete failed; prune will retry" % vm.name)
        except Exception as exc:  # noqa: BLE001
            self.log("%s: delete failed: %s" % (vm.name, exc))
        if vm.runner_id is not None:
            try:
                if not self.github.delete_runner(vm.runner_id):
                    # Already gone: an ephemeral runner removes itself after its job, so it did come
                    # online, however briefly.
                    vm.online_seen = True
                    self.start_failures = 0
            except Exception as exc:  # noqa: BLE001
                self.log("%s: could not delete runner registration: %s" % (vm.name, exc))
        if vm.jit_dir is not None:
            shutil.rmtree(vm.jit_dir, ignore_errors=True)
            vm.jit_file = None
        self.vms.pop(vm.slot, None)

    def teardown_all(self, reason):
        for vm in list(self.vms.values()):
            self.teardown(vm, reason)

    # -- hygiene -------------------------------------------------------------------------------
    def prune(self):
        self.last_prune = self.clock()
        live = {vm.name for vm in self.vms.values()}
        try:
            prune(self.tart, self.config, live, self.log)
        except Exception as exc:  # noqa: BLE001
            self.log("prune failed: %s" % exc)
        prune_jit_dirs(self.paths.jit_root, live, self.log)
        try:
            prune_registrations(self.github, self.config,
                                {vm.runner_id for vm in self.vms.values()}, self.log)
        except Exception as exc:  # noqa: BLE001
            self.log("registration prune failed: %s" % exc)

    def _write_state(self):
        state = {
            "pid": os.getpid(),
            "updated": int(self.clock()),
            "vms": sorted(vm.name for vm in self.vms.values()),
            "running": self._running(),
            "heartbeat": self.last_heartbeat and int(self.last_heartbeat),
        }
        try:
            write_private(self.paths.state, json.dumps(state, sort_keys=True) + "\n")
        except OSError as exc:
            self.log("could not write state: %s" % exc.strerror)

    # -- loop ----------------------------------------------------------------------------------
    def run(self):
        """The LaunchAgent's loop. Returns 0 after a stop (launchd then leaves it stopped)."""
        def on_term(_signum, _frame):
            self.exit_requested = True
            self.teardown_all("SIGTERM")

        signal.signal(signal.SIGTERM, on_term)
        self.log("supervisor started: %s, %d slot(s), image %s" % (self.config.host_id, self.config.slots,
                                                                   self.config.image))
        while not self.exit_requested:
            try:
                self.tick()
            except Exception as exc:  # noqa: BLE001 - keep serving; launchd restarts a crash anyway
                self.log("tick failed: %s" % exc)
            if not self.exit_requested:
                self.sleep(POLL_EVERY_S)
        self.teardown_all("supervisor exiting")
        self.heartbeat(STOPPED_HEARTBEAT)
        self._write_state()
        self.log("supervisor stopped")
        return 0


# ---------------------------------------------------------------------------
# Everything runnerctl needs from the outside world, in one injectable object
# ---------------------------------------------------------------------------

class Context:
    """The host as runnerctl sees it. Tests pass fakes for every field."""

    def __init__(self, paths=None, commands=None, transport=urllib_transport, clock=time.time,
                 sleep=time.sleep, loadavg=os.getloadavg, disk_usage=shutil.disk_usage,
                 out=None, err=None, uid=None, src_dir=None, renice=True):
        self.paths = paths or Paths.default()
        self.commands = commands or Commands()
        self.transport = transport
        self.clock = clock
        self.sleep = sleep
        self.loadavg = loadavg
        self.disk_usage = disk_usage
        self.out = out or sys.stdout
        self.err = err or sys.stderr
        self.uid = os.getuid() if uid is None else uid
        # The checkout of `main` the scripts run from (its scripts/selfhosted/ is this directory's).
        self.src_dir = src_dir or os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
        self.renice = renice

    def host(self):
        return Host(self.commands, loadavg=self.loadavg, disk_usage=self.disk_usage, home=self.paths.home)

    def log(self, echo=False):
        return Log(self.paths.log, clock=self.clock, echo=self.err if echo else None)

    def github(self, config):
        return GitHub(config.repo, read_token(self.commands, config.keychain_service), transport=self.transport)
