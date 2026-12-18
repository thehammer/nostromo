//! Environment access, the tunnel side (G2): the broker's whole request flow
//! (launcher check, limits, approval, spawn, TTL and close, reload) against a
//! fake `aws`, the audit trail, and the wire frames.
//!
//! The AWS CLI is `tests/fixtures/fake-aws`, started through a wrapper script
//! in the test's temp dir (the daemon clears the environment, so the wrapper
//! carries `FAKE_AWS_*`). Nothing calls AWS. Everything is a placeholder
//! (`000000000000`, `i-00000000000000000`, `db.example.internal`, ...).
//!
//! Time: tests that depend on a duration (the 120 s prompt, the 60 s cooldown,
//! a TTL, the reload window) run on tokio's paused clock and the broker's
//! injected wall clock; none depends on the hour. The readiness probe and the
//! fake process run in real time, so a paused test still sees the fake listen.
//! (A wait for something real inside a paused test uses `wait_until`, which
//! lets real time pass.)
//!
//! Ports: every test takes its own small range from 22000 up (below any
//! ephemeral range), so parallel tests never share a port.
//!
//! The policy side (loader, locations, launcher matching, CLI, guard) is in
//! `tests/env_access_policy.rs`.
#![cfg(unix)]

use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use nostromo::approvals::audit::{AuditLog, Entry, EnvTunnelFacts, Event};
use nostromo::approvals::guard::ProcessTable;
use nostromo::env_access::broker::{
    AuditSink, GroupSignaller, SystemSignaller, DENIAL_COOLDOWN, KILL_GRACE, LEDGER_FILE,
    PREVIEW_WINDOW, PROMPT_TIMEOUT, TIMEOUT_COOLDOWN,
};
use nostromo::env_access::policy::PolicyState;
use nostromo::env_access::{
    BrokerConfig, EnvAccessBroker, OpenRequest, Opened, TunnelRefusal, ENV_TUNNEL_CONFIRM,
};
use nostromo::ipc::orphans::ChildLedger;
use nostromo::ipc::peer::PeerTrust;
use nostromo::ipc::protocol::{ClientMsg, ServerMsg};
use nostromo::terminal::ecs::aws::AwsCliSource;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

const CAP: &str = ENV_TUNNEL_CONFIRM;
const PEER: u32 = 4242;
const LAUNCHER_PID: u32 = 4100;

fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 16, 15, 0, 0).unwrap()
}

/// Strings that must never reach the audit log, a preview or a prompt.
const SECRETS: [&str; 11] = [
    "000000000000",
    "000000000001",
    "000000000002",
    "db-new.example.internal",
    "i-00000000000000000",
    "i-00000000000000001",
    "db.example.internal",
    "db-prod.example.internal",
    "https://example.awsapps.com/start",
    "example-readonly",
    "example-prod-readonly",
];

/// Ranges handed out in this process so far.
static NEXT_RANGE: AtomicU16 = AtomicU16::new(0);

/// A range of six ports no other test uses: in this process, the next one;
/// across processes (nextest runs each test in its own), a base spread by the
/// pid, so parallel fakes do not race for the same ports.
fn port_range() -> (u32, u32) {
    let slot = u32::from(NEXT_RANGE.fetch_add(1, Ordering::SeqCst));
    let base = 20_000 + (std::process::id() % 1_500) * 6;
    let first = base + slot * 6;
    (first, first + 5)
}

// ── what the audit sink and the signaller record ─────────────────────────────

struct Rec {
    entries: Mutex<Vec<Value>>,
    log: Option<AuditLog>,
}

impl AuditSink for Rec {
    fn record(&self, entry: Entry) {
        if let Some(log) = &self.log {
            log.append(&entry).expect("write the audit log");
        }
        self.entries
            .lock()
            .unwrap()
            .push(serde_json::to_value(&entry).unwrap());
    }
}

impl Rec {
    fn all(&self) -> Vec<Value> {
        self.entries.lock().unwrap().clone()
    }
    fn of(&self, kind: &str) -> Vec<Value> {
        self.all()
            .into_iter()
            .filter(|e| e["event"] == kind)
            .collect()
    }
    fn kinds(&self) -> Vec<String> {
        self.all()
            .iter()
            .map(|e| e["event"].as_str().unwrap().to_owned())
            .collect()
    }
    fn refusal_codes(&self) -> Vec<String> {
        self.of("env_tunnel_refused")
            .iter()
            .map(|e| e["code"].as_str().unwrap().to_owned())
            .collect()
    }
}

/// Forwards to the real `killpg` and notes what was sent and when (on the
/// async clock). `alive` lets a little real time pass first: under a paused
/// clock the broker's grace loop spins on virtual time, and the fake needs real
/// milliseconds to exit after a SIGTERM.
struct Signals {
    log: Mutex<Vec<(i32, tokio::time::Instant)>>,
}

impl GroupSignaller for Signals {
    fn signal(&self, pgid: u32, sig: i32) {
        self.log
            .lock()
            .unwrap()
            .push((sig, tokio::time::Instant::now()));
        SystemSignaller.signal(pgid, sig);
    }

    fn alive(&self, pgid: u32) -> bool {
        std::thread::sleep(Duration::from_millis(20));
        SystemSignaller.alive(pgid)
    }
}

impl Signals {
    fn sent(&self) -> Vec<(i32, tokio::time::Instant)> {
        self.log.lock().unwrap().clone()
    }
    fn names(&self) -> Vec<i32> {
        self.sent().iter().map(|(s, _)| *s).collect()
    }
}

// ── the policy under test ────────────────────────────────────────────────────

/// `(id, class, access, read_only_db_user, host_class, ttl_secs)`.
type TunnelRow = (
    &'static str,
    &'static str,
    &'static str,
    bool,
    &'static str,
    Option<u64>,
);

const TUNNELS: [TunnelRow; 6] = [
    (
        "staging-portal-read",
        "staging",
        "read",
        true,
        "portal database",
        None,
    ),
    (
        "staging-reports-read",
        "staging",
        "read",
        true,
        "reports database",
        Some(7200),
    ),
    (
        "staging-portal-write",
        "staging",
        "write",
        false,
        "portal database",
        Some(1800),
    ),
    (
        "staging-restricted-read",
        "staging",
        "read",
        true,
        "portal database",
        None,
    ),
    (
        "production-portal-read",
        "production",
        "read",
        true,
        "portal database",
        None,
    ),
    (
        "production-reports-read",
        "production",
        "read",
        true,
        "reports database",
        Some(600),
    ),
];
/// In the policy, but no launcher is allowed it.
const RESTRICTED: &str = "staging-restricted-read";

/// How a test varies the policy file.
#[derive(Default, Clone)]
struct Spec {
    omit: Vec<&'static str>,
    ttl: Vec<(&'static str, u64)>,
    pin: Option<String>,
    /// Tunnel ids whose `read_only_db_user` is flipped from the standard value.
    flip_read_only: Vec<&'static str>,
    /// Tunnel ids repointed at another account and another host.
    repoint: Vec<&'static str>,
    /// Tunnel ids the launcher is granted on top of the standard ones.
    grant: Vec<&'static str>,
    /// `watcher = "..."` (default `enforce`).
    watcher: Option<&'static str>,
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn policy_text(launcher: &Path, real_pin: &str, ports: (u32, u32), spec: &Spec) -> String {
    let mut text = format!(
        "version = 1\nforbidden_roles = [\"example-admin-role\"]\nwatcher = \"{}\"\n",
        spec.watcher.unwrap_or("enforce")
    );
    let mut launcher_ids = Vec::new();
    for (id, class, access, ro, host_class, ttl) in TUNNELS {
        if spec.omit.contains(&id) {
            continue;
        }
        let ttl = spec
            .ttl
            .iter()
            .find(|(i, _)| *i == id)
            .map(|(_, t)| *t)
            .or(ttl);
        let ro = if spec.flip_read_only.contains(&id) {
            !ro
        } else {
            ro
        };
        let (role, account, target, host) = if spec.repoint.contains(&id) {
            (
                "example-readonly",
                "000000000002",
                "i-00000000000000000",
                "db-new.example.internal",
            )
        } else if class == "staging" {
            (
                "example-readonly",
                "000000000000",
                "i-00000000000000000",
                "db.example.internal",
            )
        } else {
            (
                "example-prod-readonly",
                "000000000001",
                "i-00000000000000001",
                "db-prod.example.internal",
            )
        };
        let ttl = ttl.map(|t| format!("ttl_secs = {t}\n")).unwrap_or_default();
        text.push_str(&format!(
            r#"
[[tunnel]]
id = "{id}"
class = "{class}"
access = "{access}"
host_class = "{host_class}"
read_only_db_user = {ro}
sso_start_url = "https://example.awsapps.com/start"
sso_region = "us-east-2"
sso_session = "example"
account_id = "{account}"
role_name = "{role}"
region = "us-east-2"
target = "{target}"
remote_host = "{host}"
remote_port = 3306
{ttl}"#
        ));
        if id != RESTRICTED || spec.grant.contains(&id) {
            launcher_ids.push(format!("\"{id}\""));
        }
    }
    let pin = spec.pin.clone().unwrap_or_else(|| real_pin.to_owned());
    text.push_str(&format!(
        "\n[[launcher]]\nname = \"staging-db\"\npath = \"{}\"\nsha256 = \"{pin}\"\ntunnels = [{}]\n",
        launcher.display(),
        launcher_ids.join(", ")
    ));
    text.push_str(&format!(
        "\n[ports]\nfirst = {}\nlast = {}\n",
        ports.0, ports.1
    ));
    text
}

// ── the fixture: broker, fake CLI, operators ─────────────────────────────────

/// An operator-app connection's inbox.
struct Op {
    rx: mpsc::UnboundedReceiver<ServerMsg>,
}

impl Op {
    /// Everything received since the last drain, as JSON.
    fn drain(&mut self) -> Vec<Value> {
        let mut out = Vec::new();
        while let Ok(m) = self.rx.try_recv() {
            out.push(serde_json::to_value(&m).unwrap());
        }
        out
    }
}

enum Policy {
    Valid,
    Absent,
}

struct Fx {
    dir: tempfile::TempDir,
    broker: Arc<EnvAccessBroker>,
    audit: Arc<Rec>,
    signals: Arc<Signals>,
    launcher: PathBuf,
    pin: String,
    policy_path: PathBuf,
    state_dir: PathBuf,
    aws_log: PathBuf,
    env_log: PathBuf,
    table: Arc<Mutex<Option<ProcessTable>>>,
    ports: (u32, u32),
    /// The broker's injected wall clock; a test moves it to model a sleep.
    clock: Arc<Mutex<DateTime<Utc>>>,
}

fn fake_aws() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-aws")
}

fn chmod(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn launcher_ancestry(launcher: &Path) -> ProcessTable {
    vec![
        (PEER, LAUNCHER_PID, "nostromo tunnel open x".to_owned()),
        (LAUNCHER_PID, 4000, format!("bash {}", launcher.display())),
        (4000, 1, "-zsh".to_owned()),
    ]
}

impl Fx {
    /// A broker with the standard policy and a fake `aws` in `mode` (`ok`,
    /// `expired`, `hang`, `ignore_term`; `missing` has no CLI at all).
    fn new(mode: &str) -> Self {
        Self::build(mode, Policy::Valid, false)
    }

    fn build(mode: &str, policy: Policy, log_to_disk: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let launcher = dir.path().join("launcher.sh");
        std::fs::write(&launcher, "#!/bin/sh\n# a pinned launcher\n").unwrap();
        chmod(&launcher, 0o755);
        let pin = hex_sha256(&std::fs::read(&launcher).unwrap());

        let aws_log = dir.path().join("aws-argv.log");
        let env_log = dir.path().join("aws-env.log");
        let wrapper = dir.path().join("aws");
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\n[ \"$1\" = \"--wrapper-probe\" ] && exit 0\n\
                 FAKE_AWS_MODE='{mode}' FAKE_AWS_LOG='{}' FAKE_AWS_ENV_LOG='{}' FAKE_AWS_MAX_SECS=60 exec '{}' \"$@\"\n",
                aws_log.display(),
                env_log.display(),
                fake_aws().display()
            ),
        )
        .unwrap();
        chmod(&wrapper, 0o755);
        let aws = if mode == "missing" {
            AwsCliSource::only(dir.path().join("no-such-aws"))
        } else {
            AwsCliSource::only(&wrapper)
        };

        let ports = port_range();
        let policy_path = dir.path().join("environments.toml");
        if matches!(policy, Policy::Valid) {
            std::fs::write(
                &policy_path,
                policy_text(&launcher, &pin, ports, &Spec::default()),
            )
            .unwrap();
            chmod(&policy_path, 0o644);
        }
        let state_dir = dir.path().join("state");

        let audit = Arc::new(Rec {
            entries: Mutex::new(Vec::new()),
            log: log_to_disk.then(|| AuditLog::open(&dir.path().join("audit")).unwrap()),
        });
        let signals = Arc::new(Signals {
            log: Mutex::new(Vec::new()),
        });
        let table = Arc::new(Mutex::new(Some(launcher_ancestry(&launcher))));

        let mut cfg = BrokerConfig::new(
            nostromo::env_access::PolicyLocation {
                path: policy_path.clone(),
                // SAFETY: getuid(2) has no preconditions and cannot fail.
                expected_uid: unsafe { libc::getuid() },
            },
            aws,
            state_dir.clone(),
            audit.clone(),
        );
        let t = Arc::clone(&table);
        cfg.processes = Arc::new(move || t.lock().unwrap().clone());
        cfg.focus = Arc::new(|pids: &[u32]| {
            pids.contains(&LAUNCHER_PID)
                .then(|| "cody-fixture".to_owned())
        });
        cfg.signaller = signals.clone();
        let clock = Arc::new(Mutex::new(fixed_now()));
        let c = Arc::clone(&clock);
        cfg.now = Arc::new(move || *c.lock().unwrap());
        let broker = EnvAccessBroker::start(cfg);

        Self {
            dir,
            broker,
            audit,
            signals,
            launcher,
            pin,
            policy_path,
            state_dir,
            aws_log,
            env_log,
            table,
            ports,
            clock,
        }
    }

    /// Move the broker's wall clock forward without moving tokio's clock (the
    /// Mac slept: the monotonic clock stopped, the wall clock did not).
    fn skip_wall_clock(&self, by: Duration) {
        *self.clock.lock().unwrap() += chrono::Duration::from_std(by).unwrap();
    }

    fn spec_text(&self, spec: &Spec) -> String {
        policy_text(&self.launcher, &self.pin, self.ports, spec)
    }

    /// Replace the policy file's contents (mode 0644, same owner).
    fn write_policy(&self, text: &str) {
        std::fs::write(&self.policy_path, text).unwrap();
        chmod(&self.policy_path, 0o644);
    }

    fn write_spec(&self, spec: &Spec) {
        self.write_policy(&self.spec_text(spec));
    }

    /// Who asked: `Some(args)` is the launcher's command line as `ps` shows
    /// it; `None` removes the launcher from the ancestry.
    fn set_launcher_args(&self, args: Option<&str>) {
        let mut t = self.table.lock().unwrap();
        *t = Some(match args {
            Some(a) => vec![
                (PEER, LAUNCHER_PID, "nostromo tunnel open x".to_owned()),
                (LAUNCHER_PID, 4000, a.to_owned()),
                (4000, 1, "-zsh".to_owned()),
            ],
            None => vec![
                (PEER, 4000, "nostromo tunnel open x".to_owned()),
                (4000, 1, "-zsh".to_owned()),
            ],
        });
    }

    /// The process table cannot be read at all.
    fn set_process_table_unreadable(&self) {
        *self.table.lock().unwrap() = None;
    }

    fn operator(&self, key: &str, caps: &[&str]) -> Op {
        let (tx, rx) = mpsc::unbounded_channel();
        let caps: Vec<String> = caps.iter().map(|c| (*c).to_owned()).collect();
        self.broker
            .set_operator(PeerTrust::OperatorApp, key, &caps, tx);
        Op { rx }
    }

    fn begin(&self, id: &str) -> JoinHandle<Result<Opened, TunnelRefusal>> {
        let broker = Arc::clone(&self.broker);
        let req = request(id);
        tokio::spawn(async move { broker.open(req).await })
    }

    async fn open(&self, id: &str) -> Result<Opened, TunnelRefusal> {
        self.broker.open(request(id)).await
    }

    async fn open_ok(&self, id: &str) -> Opened {
        self.open(id)
            .await
            .unwrap_or_else(|r| panic!("{id} was refused: {}", r.code()))
    }

    /// Open a tunnel that needs a click, approving it as `c1`.
    async fn open_approved(&self, op: &mut Op, id: &str) -> Opened {
        let h = self.begin(id);
        settle().await;
        let rid = only_sheet(&op.drain());
        assert!(self.broker.answer(PeerTrust::OperatorApp, "c1", &rid, true));
        h.await
            .unwrap()
            .unwrap_or_else(|r| panic!("{id}: {}", r.code()))
    }

    /// Every invocation of the AWS CLI so far, as argv without the program.
    fn invocations(&self) -> Vec<Vec<String>> {
        std::fs::read_to_string(&self.aws_log)
            .unwrap_or_default()
            .lines()
            .map(|l| {
                let argv: Vec<String> = serde_json::from_str(l).unwrap();
                argv[1..].to_vec()
            })
            .collect()
    }

    fn assert_cli_never_started(&self, why: &str) {
        assert!(
            self.invocations().is_empty(),
            "{why}: the AWS CLI must not have been started, but ran {:?}",
            self.invocations()
        );
    }
}

fn request(id: &str) -> OpenRequest {
    OpenRequest {
        tunnel_id: id.to_owned(),
        peer_pid: Some(PEER),
    }
}

/// Let every runnable task run until it waits.
async fn settle() {
    for _ in 0..30 {
        tokio::task::yield_now().await;
    }
}

/// Wait for `f` in real time (the fake runs in real time).
async fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !f() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(10)))
            .await
            .unwrap();
    }
}

fn listening(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_ok()
}

fn confirm_requests(msgs: &[Value]) -> Vec<&Value> {
    msgs.iter()
        .filter(|m| m["type"] == "env_tunnel_confirm_request")
        .collect()
}

fn resolved(msgs: &[Value]) -> Vec<String> {
    msgs.iter()
        .filter(|m| m["type"] == "env_tunnel_resolved")
        .map(|m| m["outcome"].as_str().unwrap().to_owned())
        .collect()
}

/// The request id of the one confirm request in `msgs`.
fn only_sheet(msgs: &[Value]) -> String {
    let sheets = confirm_requests(msgs);
    assert_eq!(sheets.len(), 1, "exactly one confirm request, got {msgs:?}");
    sheets[0]["request_id"].as_str().unwrap().to_owned()
}

fn j(msg: &ServerMsg) -> Value {
    serde_json::to_value(msg).unwrap()
}

// ── G2-3: the launcher, as the broker sees it ────────────────────────────────

#[tokio::test]
async fn a_request_with_no_pinned_launcher_in_its_ancestry_is_refused_launcher_not_sanctioned() {
    let fx = Fx::new("ok");
    let mut op = fx.operator("c1", &[CAP]);

    fx.set_launcher_args(None);
    assert_eq!(
        fx.open("staging-portal-read").await,
        Err(TunnelRefusal::LauncherNotSanctioned)
    );
    assert_eq!(
        fx.open("production-portal-read").await,
        Err(TunnelRefusal::LauncherNotSanctioned)
    );

    // An unrelated script, or a script that only mentions the launcher.
    for args in [
        "bash /somewhere/else.sh".to_owned(),
        format!("cat {}", fx.launcher.display()),
        format!("python3 {}", fx.launcher.display()),
    ] {
        fx.set_launcher_args(Some(args.as_str()));
        assert_eq!(
            fx.open("staging-portal-read").await,
            Err(TunnelRefusal::LauncherNotSanctioned),
            "{args}"
        );
    }

    // No way to read the process table, or no pid for the asker: no ancestry,
    // so nothing vouches for the request even though the launcher is "there".
    fx.set_process_table_unreadable();
    assert_eq!(
        fx.open("staging-portal-read").await,
        Err(TunnelRefusal::LauncherNotSanctioned),
        "an unreadable process table fails closed"
    );
    fx.set_launcher_args(Some(format!("bash {}", fx.launcher.display()).as_str()));
    let r = fx
        .broker
        .open(OpenRequest {
            tunnel_id: "staging-portal-read".into(),
            peer_pid: None,
        })
        .await;
    assert_eq!(
        r,
        Err(TunnelRefusal::LauncherNotSanctioned),
        "an asker with no known pid"
    );

    assert!(
        op.drain().is_empty(),
        "nobody was asked to approve a request nothing vouches for"
    );
    fx.assert_cli_never_started("no sanctioned launcher");
    assert!(fx
        .audit
        .refusal_codes()
        .iter()
        .all(|c| c == "launcher_not_sanctioned"));
    assert!(fx.audit.of("env_tunnel_opened").is_empty());
}

#[tokio::test]
async fn a_launcher_that_is_not_allowed_the_tunnel_is_refused_launcher_not_sanctioned() {
    let fx = Fx::new("ok");
    assert_eq!(
        fx.open(RESTRICTED).await,
        Err(TunnelRefusal::LauncherNotSanctioned)
    );
    fx.assert_cli_never_started("launcher not allowed that tunnel");
    // The same launcher may still open one it is allowed.
    let o = fx.open_ok("staging-portal-read").await;
    assert_eq!(o.tunnel_id, "staging-portal-read");
    fx.broker.shutdown().await;
}

#[tokio::test]
async fn a_launcher_whose_file_changed_after_the_pin_is_refused_launcher_hash_mismatch() {
    let fx = Fx::new("ok");
    let mut op = fx.operator("c1", &[CAP]);
    std::fs::write(&fx.launcher, "#!/bin/sh\n# edited after it was pinned\n").unwrap();
    for id in ["staging-portal-read", "production-portal-read"] {
        assert_eq!(
            fx.open(id).await,
            Err(TunnelRefusal::LauncherHashMismatch),
            "{id}"
        );
    }
    assert!(
        op.drain().is_empty(),
        "no prompt for a launcher that does not match its pin"
    );
    fx.assert_cli_never_started("launcher hash mismatch");
    assert!(fx
        .audit
        .refusal_codes()
        .iter()
        .all(|c| c == "launcher_hash_mismatch"));
}

#[tokio::test]
async fn a_launcher_run_as_bash_path_slash_bin_bash_path_or_directly_is_recognised() {
    let fx = Fx::new("ok");
    let path = fx.launcher.display().to_string();
    for args in [
        format!("bash {path}"),
        format!("/bin/bash {path} staging"),
        path.clone(),
    ] {
        fx.set_launcher_args(Some(args.as_str()));
        let opened = fx
            .open("staging-portal-read")
            .await
            .unwrap_or_else(|r| panic!("{args:?} was refused: {}", r.code()));
        assert!(listening(opened.port as u16), "{args:?}");
        fx.broker.close("staging-portal-read").await.unwrap();
    }
    let launchers: Vec<Value> = fx.audit.of("env_tunnel_opened");
    assert_eq!(launchers.len(), 3);
    assert!(launchers.iter().all(|e| e["launcher"] == "staging-db"));
}

// ── G2-4: approval ───────────────────────────────────────────────────────────

#[tokio::test]
async fn a_staging_read_through_a_read_only_user_opens_without_asking_anyone() {
    let fx = Fx::new("ok");
    let mut capable = fx.operator("c1", &[CAP]);
    let opened = fx.open_ok("staging-portal-read").await;
    assert!(listening(opened.port as u16));
    assert!(
        capable.drain().is_empty(),
        "no confirm request, no resolved frame"
    );
    assert_eq!(
        fx.audit.kinds(),
        [
            "env_policy_loaded",
            "env_tunnel_requested",
            "env_tunnel_auto_allowed",
            "env_tunnel_opened"
        ]
    );
    fx.broker.shutdown().await;
}

#[tokio::test]
async fn a_staging_write_asks_the_capable_operator_connections_once_and_opens_on_approval() {
    let fx = Fx::new("ok");
    let mut c1 = fx.operator("c1", &[CAP]);
    let mut c4 = fx.operator("c4", &[CAP, "something_else"]);
    let mut incapable = fx.operator("c2", &["something_else"]);
    let (tx, mut other) = mpsc::unbounded_channel();
    fx.broker
        .set_operator(PeerTrust::LocalOther, "c3", &[CAP.to_owned()], tx);

    let h = fx.begin("staging-portal-write");
    settle().await;
    assert!(!h.is_finished(), "it waits for the person");
    let (m1, m4) = (c1.drain(), c4.drain());
    let rid = only_sheet(&m1);
    assert_eq!(
        only_sheet(&m4),
        rid,
        "both capable connections get the same request"
    );
    assert!(
        incapable.drain().is_empty(),
        "a connection that did not declare env_tunnel_confirm gets nothing"
    );
    assert!(
        other.try_recv().is_err(),
        "a local peer that is not the app gets nothing, even with the capability"
    );

    let sheet = confirm_requests(&m1)[0].clone();
    assert_eq!(sheet["tunnel_id"], "staging-portal-write");
    assert_eq!(sheet["class"], "staging");
    assert_eq!(sheet["access"], "write");
    assert_eq!(sheet["host_class"], "portal database");
    assert_eq!(sheet["launcher"], "staging-db");
    assert_eq!(sheet["ttl_secs"], 1800);
    assert_eq!(
        sheet["focus_tag"], "cody-fixture",
        "the agent session found in the asker's ancestry"
    );
    assert_eq!(sheet["expires_at"], "2026-12-16T15:02:00Z", "now + 120 s");
    let text = sheet.to_string();
    for secret in SECRETS {
        assert!(!text.contains(secret), "the prompt leaks {secret}");
    }
    assert!(
        !text.contains(&fx.launcher.display().to_string()),
        "nor the launcher's path"
    );

    // Answers that must change nothing.
    assert!(
        !fx.broker.answer(PeerTrust::LocalOther, "c1", &rid, true),
        "not the app"
    );
    assert!(
        !fx.broker.answer(PeerTrust::Tcp, "c1", &rid, true),
        "not a local peer"
    );
    assert!(
        !fx.broker.answer(PeerTrust::Paired, "c1", &rid, true),
        "not the app"
    );
    assert!(
        !fx.broker.answer(PeerTrust::OperatorApp, "c2", &rid, true),
        "a connection that was not asked"
    );
    assert!(
        !fx.broker.answer(PeerTrust::OperatorApp, "c3", &rid, true),
        "a connection that was not asked"
    );
    let _late = fx.operator("c5", &[CAP]);
    assert!(
        !fx.broker.answer(PeerTrust::OperatorApp, "c5", &rid, true),
        "joined after the sheet went out"
    );
    assert!(
        !fx.broker
            .answer(PeerTrust::OperatorApp, "c1", "some-other-request", true),
        "wrong request id"
    );
    settle().await;
    assert!(!h.is_finished(), "none of those answered it");
    assert!(fx.invocations().is_empty());

    assert!(fx.broker.answer(PeerTrust::OperatorApp, "c1", &rid, true));
    let opened = h.await.unwrap().expect("approved");
    assert_eq!(opened.tunnel_id, "staging-portal-write");
    assert!(listening(opened.port as u16));
    assert!(
        !fx.broker.answer(PeerTrust::OperatorApp, "c4", &rid, true),
        "answered once"
    );

    assert_eq!(resolved(&c1.drain()), ["approved"]);
    assert_eq!(resolved(&c4.drain()), ["approved"]);
    assert!(incapable.drain().is_empty());

    let kinds = fx.audit.kinds();
    assert_eq!(
        &kinds[1..],
        [
            "env_tunnel_requested",
            "env_tunnel_approved",
            "env_tunnel_opened"
        ]
    );
    assert_eq!(
        fx.audit.of("env_tunnel_approved")[0]["approver"],
        "operator_app:c1"
    );
    fx.broker.shutdown().await;
}

#[tokio::test]
async fn every_production_request_asks_and_the_tunnel_uses_only_its_own_facts() {
    let fx = Fx::new("ok");
    let mut op = fx.operator("c1", &[CAP]);

    let h = fx.begin("production-portal-read");
    settle().await;
    let msgs = op.drain();
    let sheet = confirm_requests(&msgs)[0].clone();
    assert_eq!(sheet["class"], "production");
    assert_eq!(sheet["access"], "read");
    assert_eq!(sheet["ttl_secs"], 900);
    assert_eq!(sheet["tunnel_id"], "production-portal-read");
    let rid = sheet["request_id"].as_str().unwrap().to_owned();
    assert!(fx.broker.answer(PeerTrust::OperatorApp, "c1", &rid, true));
    let opened = h.await.unwrap().expect("approved");
    assert_eq!(
        opened.expires_at,
        fixed_now() + chrono::Duration::seconds(900)
    );

    // The daemon's AWS config describes this tunnel and nothing else.
    let config = std::fs::read_to_string(fx.state_dir.join("aws-config")).unwrap();
    assert!(
        config.contains("[profile nostromo-production-portal-read]"),
        "{config}"
    );
    assert!(config.contains("[sso-session example]"));
    assert!(config.contains("000000000001"));
    assert!(config.contains("example-prod-readonly"));
    for other in [
        "000000000000",
        "example-readonly",
        "staging-portal-read",
        "nostromo-staging",
    ] {
        assert!(
            !config.contains(other),
            "the production config mentions {other}:\n{config}"
        );
    }
    assert_eq!(config.matches("[profile ").count(), 1);
    fx.broker.shutdown().await;
}

#[tokio::test]
async fn a_denial_refuses_the_request_closes_the_sheet_and_starts_no_cli() {
    let fx = Fx::new("ok");
    let mut op = fx.operator("c1", &[CAP]);
    let h = fx.begin("production-portal-read");
    settle().await;
    let rid = only_sheet(&op.drain());
    assert!(fx.broker.answer(PeerTrust::OperatorApp, "c1", &rid, false));
    assert_eq!(h.await.unwrap(), Err(TunnelRefusal::Denied));
    assert_eq!(resolved(&op.drain()), ["denied"]);
    assert!(fx.broker.list().is_empty());
    fx.assert_cli_never_started("a denial");
    let denied = fx.audit.of("env_tunnel_denied");
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0]["approver"], "operator_app:c1");
    assert!(fx.audit.of("env_tunnel_opened").is_empty());
    assert_eq!(TunnelRefusal::Denied.code(), "denied");
}

#[tokio::test(start_paused = true)]
async fn no_answer_within_120_seconds_times_out_and_starts_no_cli() {
    assert_eq!(PROMPT_TIMEOUT, Duration::from_secs(120));
    let fx = Fx::new("ok");
    let mut op = fx.operator("c1", &[CAP]);
    let h = fx.begin("staging-portal-write");
    settle().await;
    let rid = only_sheet(&op.drain());

    tokio::time::advance(Duration::from_secs(119)).await;
    settle().await;
    assert!(!h.is_finished(), "still waiting at 119 s");
    tokio::time::advance(Duration::from_secs(2)).await;
    assert_eq!(h.await.unwrap(), Err(TunnelRefusal::TimedOut));

    assert_eq!(resolved(&op.drain()), ["timed_out"]);
    assert!(
        !fx.broker.answer(PeerTrust::OperatorApp, "c1", &rid, true),
        "too late"
    );
    fx.assert_cli_never_started("a timeout");
    assert_eq!(fx.audit.of("env_tunnel_timed_out").len(), 1);
    assert!(fx.broker.list().is_empty());
    assert_eq!(TunnelRefusal::TimedOut.code(), "timed_out");
}

#[tokio::test]
async fn with_no_operator_able_to_confirm_a_prompted_request_is_refused_no_operator() {
    let fx = Fx::new("ok");
    for id in ["staging-portal-write", "production-portal-read"] {
        assert_eq!(
            fx.open(id).await,
            Err(TunnelRefusal::NoOperator),
            "nobody connected: {id}"
        );
    }
    // An operator app that did not declare the capability.
    let mut incapable = fx.operator("c2", &["something_else"]);
    // A local peer that is not the app, with the capability.
    for trust in [PeerTrust::LocalOther, PeerTrust::Tcp, PeerTrust::Paired] {
        let (tx, mut rx) = mpsc::unbounded_channel();
        fx.broker.set_operator(trust, "c3", &[CAP.to_owned()], tx);
        for id in ["staging-portal-write", "production-portal-read"] {
            assert_eq!(
                fx.open(id).await,
                Err(TunnelRefusal::NoOperator),
                "{trust:?}: {id}"
            );
        }
        assert!(rx.try_recv().is_err(), "{trust:?} is sent nothing");
    }
    assert!(
        incapable.drain().is_empty(),
        "a connection without the capability is sent nothing"
    );
    fx.assert_cli_never_started("no operator");
    assert!(fx.audit.refusal_codes().iter().all(|c| c == "no_operator"));
    assert_eq!(TunnelRefusal::NoOperator.code(), "no_operator");
}

#[tokio::test]
async fn an_auto_allowed_read_does_not_need_an_operator_at_all() {
    let fx = Fx::new("ok");
    let o = fx.open_ok("staging-portal-read").await;
    assert!(listening(o.port as u16));
    fx.broker.shutdown().await;
}

#[tokio::test]
async fn losing_the_only_operator_that_was_asked_ends_the_prompt_with_no_operator() {
    let fx = Fx::new("ok");
    let _op = fx.operator("c1", &[CAP]);
    let h = fx.begin("production-portal-read");
    settle().await;
    fx.broker.remove_operator("c1");
    assert_eq!(h.await.unwrap(), Err(TunnelRefusal::NoOperator));
    fx.assert_cli_never_started("the operator went away");
}

#[tokio::test]
async fn an_asker_that_goes_away_ends_its_prompt_and_frees_the_slot_for_the_next_request() {
    let fx = Fx::new("ok");
    let mut op = fx.operator("c1", &[CAP]);
    let (gone_tx, gone_rx) = oneshot::channel::<()>();
    let broker = Arc::clone(&fx.broker);
    let h = tokio::spawn(async move {
        broker
            .open_until(request("production-portal-read"), async {
                let _ = gone_rx.await;
            })
            .await
    });
    settle().await;
    let rid = only_sheet(&op.drain());
    gone_tx.send(()).unwrap();
    assert_eq!(h.await.unwrap(), Err(TunnelRefusal::RequesterGone));
    assert_eq!(resolved(&op.drain()), ["requester_gone"]);
    assert!(!fx.broker.answer(PeerTrust::OperatorApp, "c1", &rid, true));
    fx.assert_cli_never_started("the asker left");

    // Nothing is left pending: another tunnel's request prompts afresh (the
    // same id waits out its cooldown, see the requester-leaves test).
    let again = fx.begin("production-reports-read");
    settle().await;
    let rid = only_sheet(&op.drain());
    assert!(fx.broker.answer(PeerTrust::OperatorApp, "c1", &rid, false));
    assert_eq!(again.await.unwrap(), Err(TunnelRefusal::Denied));
}

// ── G2-5: spawn ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_port_forward_is_started_with_exactly_the_policy_s_arguments_and_a_clean_environment() {
    let fx = Fx::new("ok");
    let opened = fx.open_ok("staging-portal-read").await;
    assert!(
        (fx.ports.0..=fx.ports.1).contains(&u32::from(opened.port)),
        "the port {} is inside the policy's range {:?}",
        opened.port,
        fx.ports
    );
    assert!(listening(opened.port));

    let runs = fx.invocations();
    assert_eq!(runs.len(), 1, "one CLI run: {runs:?}");
    let want: Vec<String> = [
        "ssm",
        "start-session",
        "--target",
        "i-00000000000000000",
        "--document-name",
        "AWS-StartPortForwardingSessionToRemoteHost",
        "--parameters",
        format!(
            "host=db.example.internal,portNumber=3306,localPortNumber={}",
            opened.port
        )
        .as_str(),
        "--profile",
        "nostromo-staging-portal-read",
        "--region",
        "us-east-2",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    assert_eq!(runs[0], want);
    assert!(
        !runs.iter().flatten().any(|a| a == "sso"),
        "the daemon never runs `aws sso`"
    );

    // The environment it ran with.
    let line = std::fs::read_to_string(&fx.env_log).unwrap();
    let logged: Value = serde_json::from_str(line.lines().last().unwrap()).unwrap();
    let env = logged["ENV"].as_object().unwrap();
    assert_eq!(
        env["AWS_CONFIG_FILE"],
        fx.state_dir.join("aws-config").display().to_string()
    );
    assert_eq!(
        env["AWS_SHARED_CREDENTIALS_FILE"],
        fx.state_dir.join("aws-credentials").display().to_string()
    );
    for key in env.keys() {
        assert!(
            !key.starts_with("NOSTROMO_"),
            "{key} leaked into the CLI's environment"
        );
    }
    for key in [
        "AWS_PROFILE",
        "AWS_DEFAULT_PROFILE",
        "AWS_ACCESS_KEY_ID",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SESSION_TOKEN",
        "AWS_ENDPOINT_URL",
    ] {
        assert!(
            !env.contains_key(key),
            "{key} must not be set for the tunnel's CLI"
        );
    }

    // The daemon's own AWS files: private, and this entry's facts only.
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&fx.state_dir), 0o700);
    assert_eq!(mode(&fx.state_dir.join("aws-config")), 0o600);
    assert_eq!(mode(&fx.state_dir.join("aws-credentials")), 0o600);
    assert_eq!(
        std::fs::read(fx.state_dir.join("aws-credentials"))
            .unwrap()
            .len(),
        0
    );
    let config = std::fs::read_to_string(fx.state_dir.join("aws-config")).unwrap();
    for must in [
        "[profile nostromo-staging-portal-read]",
        "[sso-session example]",
        "000000000000",
        "example-readonly",
        "us-east-2",
        "https://example.awsapps.com/start",
    ] {
        assert!(config.contains(must), "the config lacks {must}:\n{config}");
    }
    for never in [
        "db.example.internal",
        "i-00000000000000000",
        "3306",
        "000000000001",
        "production",
    ] {
        assert!(
            !config.contains(never),
            "the config carries {never}:\n{config}"
        );
    }
    assert_eq!(config.matches("[profile ").count(), 1);
    fx.broker.shutdown().await;
}

#[tokio::test]
async fn the_open_tunnel_is_listed_with_its_class_label_port_and_expiry() {
    let fx = Fx::new("ok");
    let opened = fx.open_ok("staging-portal-read").await;
    assert_eq!(
        opened.expires_at,
        fixed_now() + chrono::Duration::seconds(3600)
    );
    let list = fx.broker.list();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].tunnel_id, "staging-portal-read");
    assert_eq!(list[0].host_class, "portal database");
    assert_eq!(list[0].port, opened.port);
    assert_eq!(list[0].expires_at, "2026-12-16T16:00:00Z");
    assert_eq!(serde_json::to_value(&list[0]).unwrap()["class"], "staging");
    assert_eq!(serde_json::to_value(&list[0]).unwrap()["access"], "read");
    let text = serde_json::to_string(&list).unwrap();
    for secret in SECRETS {
        assert!(!text.contains(secret), "the list leaks {secret}");
    }
    fx.broker.shutdown().await;
}

#[tokio::test]
async fn an_expired_sso_session_is_refused_aws_session_expired_and_frees_the_slot() {
    let fx = Fx::new("expired");
    for _ in 0..2 {
        assert_eq!(
            fx.open("staging-portal-read").await,
            Err(TunnelRefusal::AwsSessionExpired),
            "the second try is refused for the same reason, not as a limit"
        );
    }
    assert!(fx.broker.list().is_empty());
    assert_eq!(
        fx.audit.refusal_codes(),
        ["aws_session_expired", "aws_session_expired"]
    );
    assert!(
        fx.invocations().iter().all(|a| a[0] == "ssm"),
        "only the port-forward was run"
    );
    assert_eq!(
        TunnelRefusal::AwsSessionExpired.code(),
        "aws_session_expired"
    );
}

#[tokio::test]
async fn a_missing_aws_cli_is_refused_tunnel_failed() {
    let fx = Fx::new("missing");
    assert_eq!(
        fx.open("staging-portal-read").await,
        Err(TunnelRefusal::TunnelFailed)
    );
    assert!(fx.broker.list().is_empty());
    assert_eq!(fx.audit.refusal_codes(), ["tunnel_failed"]);
    assert_eq!(TunnelRefusal::TunnelFailed.code(), "tunnel_failed");
}

#[tokio::test]
async fn a_port_forward_that_never_listens_is_refused_tunnel_failed_and_stopped() {
    // The broker waits 15 s of real time for the port.
    let fx = Fx::new("hang");
    let started = std::time::Instant::now();
    assert_eq!(
        fx.open("staging-portal-read").await,
        Err(TunnelRefusal::TunnelFailed)
    );
    assert!(
        started.elapsed() >= Duration::from_secs(10),
        "it gave the CLI time to start listening"
    );
    assert!(fx.broker.list().is_empty());
    assert_eq!(fx.audit.refusal_codes(), ["tunnel_failed"]);
    assert_eq!(
        fx.signals.names().first(),
        Some(&libc::SIGTERM),
        "what it started was stopped"
    );
    assert!(fx.audit.of("env_tunnel_opened").is_empty());
}

// ── G2-6: ttl, close, shutdown, reload, leftovers ────────────────────────────

#[tokio::test(start_paused = true)]
async fn a_tunnel_is_stopped_with_sigterm_when_its_ttl_ends() {
    let fx = Fx::new("ok");
    let opened = fx.open_ok("staging-portal-read").await;
    let port = opened.port;

    tokio::time::advance(Duration::from_secs(3599)).await;
    settle().await;
    assert!(
        fx.signals.sent().is_empty(),
        "nothing is sent before the ttl"
    );
    assert_eq!(fx.broker.list().len(), 1);
    assert!(listening(port));

    tokio::time::advance(Duration::from_secs(2)).await;
    wait_until("the tunnel to close", || {
        !fx.audit.of("env_tunnel_closed").is_empty()
    })
    .await;

    assert_eq!(
        fx.signals.names(),
        [libc::SIGTERM],
        "SIGTERM was enough: no SIGKILL"
    );
    let closed = fx.audit.of("env_tunnel_closed");
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0]["reason"], "ttl");
    assert_eq!(closed[0]["tunnel_id"], "staging-portal-read");
    assert!(fx.broker.list().is_empty());
    assert!(!listening(port), "the port is shut");
}

#[tokio::test(start_paused = true)]
async fn a_tunnel_closes_when_the_wall_clock_passes_its_expiry_even_if_the_monotonic_clock_has_not()
{
    // The Mac slept: tokio's clock stopped, the wall clock did not.
    let fx = Fx::new("ok");
    let opened = fx.open_ok("staging-portal-read").await;
    let port = opened.port;

    // Time passes on both clocks, but the wall clock is short of the expiry.
    fx.skip_wall_clock(Duration::from_secs(3599));
    tokio::time::advance(Duration::from_secs(31)).await;
    settle().await;
    assert!(
        fx.signals.sent().is_empty(),
        "nothing is sent while the wall clock is before the expiry"
    );
    assert_eq!(fx.broker.list().len(), 1);
    assert!(fx.audit.of("env_tunnel_closed").is_empty());

    // The wall clock passes the expiry; tokio has moved only a little.
    fx.skip_wall_clock(Duration::from_secs(2));
    tokio::time::advance(Duration::from_secs(31)).await;
    wait_until("the tunnel to close", || {
        !fx.audit.of("env_tunnel_closed").is_empty()
    })
    .await;

    assert_eq!(fx.signals.names(), [libc::SIGTERM]);
    let closed = fx.audit.of("env_tunnel_closed");
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0]["reason"], "ttl");
    assert_eq!(closed[0]["tunnel_id"], "staging-portal-read");
    assert!(fx.broker.list().is_empty());
    assert!(!listening(port), "the port is shut");
}

#[tokio::test(start_paused = true)]
async fn a_tunnel_that_ignores_sigterm_gets_sigkill_five_seconds_later() {
    assert_eq!(KILL_GRACE, Duration::from_secs(5));
    let fx = Fx::new("ignore_term");
    let opened = fx.open_ok("staging-portal-read").await;
    assert!(listening(opened.port));

    tokio::time::advance(Duration::from_secs(3601)).await;
    // `wait_until` waits in real time and keeps the paused clock from moving
    // on its own, so the grace is moved through by hand once SIGTERM is out.
    wait_until("SIGTERM", || fx.signals.names() == [libc::SIGTERM]).await;
    tokio::time::advance(KILL_GRACE).await;
    wait_until("the tunnel to close", || {
        !fx.audit.of("env_tunnel_closed").is_empty()
    })
    .await;

    let sent = fx.signals.sent();
    assert_eq!(
        sent.iter().map(|(s, _)| *s).collect::<Vec<_>>(),
        [libc::SIGTERM, libc::SIGKILL]
    );
    let gap = sent[1].1 - sent[0].1;
    assert!(
        gap >= KILL_GRACE,
        "SIGKILL came after {gap:?}, before the grace ended"
    );
    assert!(
        gap < KILL_GRACE + Duration::from_secs(2),
        "and not much later: {gap:?}"
    );
    assert_eq!(fx.audit.of("env_tunnel_closed")[0]["reason"], "ttl");
    wait_until("the killed process to be gone", || !listening(opened.port)).await;
}

#[test]
fn there_is_no_message_that_extends_a_tunnel() {
    for text in [
        r#"{"type":"env_tunnel_extend","tunnel_id":"staging-portal-read"}"#,
        r#"{"type":"env_tunnel_extend","tunnel_id":"staging-portal-read","secs":3600}"#,
        r#"{"type":"env_tunnel_renew","tunnel_id":"staging-portal-read"}"#,
    ] {
        assert!(
            serde_json::from_str::<ClientMsg>(text).is_err(),
            "{text} must not parse"
        );
    }
}

#[tokio::test]
async fn closing_a_tunnel_stops_it_and_a_tunnel_that_is_not_open_cannot_be_closed() {
    let fx = Fx::new("ok");
    let opened = fx.open_ok("staging-portal-read").await;
    assert_eq!(fx.broker.close("staging-portal-read").await, Ok(()));
    assert!(!listening(opened.port));
    assert!(fx.broker.list().is_empty());
    let closed = fx.audit.of("env_tunnel_closed");
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0]["reason"], "closed");

    assert_eq!(
        fx.broker.close("staging-portal-read").await,
        Err(TunnelRefusal::NotOpen)
    );
    assert_eq!(
        fx.broker.close("no-such-tunnel").await,
        Err(TunnelRefusal::NotOpen)
    );
    assert_eq!(TunnelRefusal::NotOpen.code(), "not_open");

    // The tunnel can be opened again once closed.
    let again = fx.open_ok("staging-portal-read").await;
    assert!(listening(again.port));
    fx.broker.shutdown().await;
}

#[tokio::test]
async fn shutting_the_broker_down_closes_every_tunnel_with_reason_shutdown() {
    let fx = Fx::new("ok");
    let a = fx.open_ok("staging-portal-read").await;
    let b = fx.open_ok("staging-reports-read").await;
    assert_ne!(a.port, b.port, "two tunnels, two ports");
    fx.broker.shutdown().await;
    assert!(fx.broker.list().is_empty());
    assert!(!listening(a.port) && !listening(b.port));
    let closed = fx.audit.of("env_tunnel_closed");
    assert_eq!(closed.len(), 2);
    assert!(closed.iter().all(|e| e["reason"] == "shutdown"));
}

#[tokio::test]
async fn a_reload_that_changes_or_removes_an_open_tunnel_closes_it_and_leaves_the_others() {
    let fx = Fx::new("ok");
    let portal = fx.open_ok("staging-portal-read").await;
    let reports = fx.open_ok("staging-reports-read").await;

    // Change only the reports tunnel's entry.
    fx.write_spec(&Spec {
        ttl: vec![("staging-reports-read", 7000)],
        ..Spec::default()
    });
    let preview = fx
        .broker
        .preview(PeerTrust::OperatorApp, "c1")
        .expect("a preview");
    let pid = j(&preview)["preview_id"].as_str().unwrap().to_owned();
    let state = fx
        .broker
        .confirm_reload(PeerTrust::OperatorApp, "c1", &pid)
        .await
        .expect("a reply");
    assert_eq!(j(&state)["state"], "loaded");
    assert!(
        !listening(reports.port),
        "the changed entry's tunnel is closed"
    );
    assert!(listening(portal.port), "the unchanged one is left alone");
    let closed = fx.audit.of("env_tunnel_closed");
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0]["reason"], "policy_changed");
    assert_eq!(closed[0]["tunnel_id"], "staging-reports-read");
    assert_eq!(fx.broker.list().len(), 1);

    // Remove the remaining one.
    fx.write_spec(&Spec {
        omit: vec!["staging-portal-read"],
        ..Spec::default()
    });
    let preview = fx.broker.preview(PeerTrust::OperatorApp, "c1").unwrap();
    let pid = j(&preview)["preview_id"].as_str().unwrap().to_owned();
    fx.broker
        .confirm_reload(PeerTrust::OperatorApp, "c1", &pid)
        .await
        .unwrap();
    assert!(!listening(portal.port));
    assert!(fx.broker.list().is_empty());
    assert_eq!(fx.audit.of("env_tunnel_closed").len(), 2);
    assert!(fx
        .audit
        .of("env_tunnel_closed")
        .iter()
        .all(|e| e["reason"] == "policy_changed"));
}

#[tokio::test]
async fn reloading_to_a_rejected_policy_closes_every_tunnel_and_refuses_new_ones() {
    let fx = Fx::new("ok");
    let o = fx.open_ok("staging-portal-read").await;
    fx.write_policy("not toml [");
    let preview = j(&fx.broker.preview(PeerTrust::OperatorApp, "c1").unwrap());
    assert_eq!(preview["state"], "rejected");
    assert_eq!(preview["reason"], "parse_error");
    assert!(listening(o.port), "a preview changes nothing");
    let pid = preview["preview_id"].as_str().unwrap();
    let state = j(&fx
        .broker
        .confirm_reload(PeerTrust::OperatorApp, "c1", pid)
        .await
        .unwrap());
    assert_eq!(state["state"], "rejected");
    assert_eq!(state["reason"], "parse_error");
    assert!(!listening(o.port));
    assert_eq!(
        fx.audit.of("env_tunnel_closed")[0]["reason"],
        "policy_changed"
    );
    assert_eq!(
        fx.open("staging-portal-read").await,
        Err(TunnelRefusal::PolicyRejected)
    );
    assert_eq!(
        fx.audit.of("env_policy_rejected").last().unwrap()["reason"],
        "parse_error"
    );
}

/// A shell that sleeps, in its own group, and what it takes to stop it.
struct LeftBehind(Child);

impl Drop for LeftBehind {
    fn drop(&mut self) {
        // SAFETY: the group is the one this test created for this child.
        unsafe { libc::killpg(self.0.id() as libc::pid_t, libc::SIGKILL) };
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn a_tunnel_process_group_left_by_an_earlier_run_is_stopped_when_the_broker_starts() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&state_dir).unwrap();
    let script = dir.path().join("tunnel.sh");
    std::fs::write(&script, "#!/bin/sh\nsleep 300\n").unwrap();
    chmod(&script, 0o755);
    let mut left = LeftBehind(
        Command::new("/bin/sh")
            .arg(&script)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let pid = left.0.id();
    {
        // The previous daemon: it recorded the group, then died without clearing.
        let ledger = ChildLedger::new(state_dir.join(LEDGER_FILE));
        ledger.record(pid, true, &script);
    }
    std::thread::sleep(Duration::from_millis(100));
    assert!(left.0.try_wait().unwrap().is_none(), "setup: it is running");

    let rec = Arc::new(Rec {
        entries: Mutex::new(Vec::new()),
        log: None,
    });
    let cfg = BrokerConfig::new(
        nostromo::env_access::PolicyLocation {
            path: dir.path().join("environments.toml"),
            // SAFETY: getuid(2) has no preconditions and cannot fail.
            expected_uid: unsafe { libc::getuid() },
        },
        AwsCliSource::only("/nonexistent/aws"),
        state_dir,
        rec,
    );
    let _broker = EnvAccessBroker::start(cfg);

    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        if left.0.try_wait().unwrap().is_some() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the leftover group is still running"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

// ── G2-7: limits ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_second_production_tunnel_while_one_is_open_is_refused_limit_reached() {
    let fx = Fx::new("ok");
    let mut op = fx.operator("c1", &[CAP]);
    let first = fx.open_approved(&mut op, "production-portal-read").await;

    assert_eq!(
        fx.open("production-reports-read").await,
        Err(TunnelRefusal::LimitReached)
    );
    assert!(
        op.drain()
            .iter()
            .all(|m| m["type"] != "env_tunnel_confirm_request"),
        "no prompt for a request over the limit"
    );
    assert_eq!(fx.audit.refusal_codes(), ["limit_reached"]);
    assert_eq!(fx.invocations().len(), 1, "no second CLI");
    assert!(listening(first.port));

    // Once the first is closed the limit is free again.
    fx.broker.close("production-portal-read").await.unwrap();
    let second = fx.open_approved(&mut op, "production-reports-read").await;
    assert_eq!(second.tunnel_id, "production-reports-read");
    fx.broker.shutdown().await;
    assert_eq!(TunnelRefusal::LimitReached.code(), "limit_reached");
}

#[tokio::test]
async fn at_most_two_staging_tunnels_and_the_same_tunnel_never_twice() {
    let fx = Fx::new("ok");
    let mut op = fx.operator("c1", &[CAP]);
    let a = fx.open_ok("staging-portal-read").await;
    let b = fx.open_ok("staging-reports-read").await;

    assert_eq!(
        fx.open("staging-portal-write").await,
        Err(TunnelRefusal::LimitReached),
        "a third staging tunnel"
    );
    assert_eq!(
        fx.open("staging-portal-read").await,
        Err(TunnelRefusal::LimitReached),
        "the same tunnel again"
    );
    assert!(op.drain().is_empty(), "over the limit: no prompt");

    // Asking again did not extend or replace the open one.
    let list = fx.broker.list();
    assert_eq!(list.len(), 2);
    let portal = list
        .iter()
        .find(|t| t.tunnel_id == "staging-portal-read")
        .unwrap();
    assert_eq!(portal.port, a.port);
    assert_eq!(portal.expires_at, "2026-12-16T16:00:00Z");
    assert!(listening(a.port) && listening(b.port));

    // A production tunnel is a different budget.
    let p = fx.open_approved(&mut op, "production-portal-read").await;
    assert!(listening(p.port));
    fx.broker.shutdown().await;
}

#[tokio::test]
async fn only_one_prompt_at_a_time_a_second_one_is_refused_request_pending() {
    let fx = Fx::new("ok");
    let mut op = fx.operator("c1", &[CAP]);
    let first = fx.begin("production-portal-read");
    settle().await;
    let rid = only_sheet(&op.drain());

    assert_eq!(
        fx.open("staging-portal-write").await,
        Err(TunnelRefusal::RequestPending)
    );
    assert_eq!(
        fx.open("production-reports-read").await,
        Err(TunnelRefusal::RequestPending)
    );
    assert!(op.drain().is_empty(), "no second sheet while one is open");
    assert_eq!(
        fx.audit.refusal_codes(),
        ["request_pending", "request_pending"]
    );

    // A request that needs no click is not held up by someone else's prompt.
    let auto = fx.open_ok("staging-portal-read").await;
    assert!(listening(auto.port));

    assert!(fx.broker.answer(PeerTrust::OperatorApp, "c1", &rid, true));
    first
        .await
        .unwrap()
        .expect("the first request was approved");
    fx.broker.shutdown().await;
    assert_eq!(TunnelRefusal::RequestPending.code(), "request_pending");
}

#[tokio::test(start_paused = true)]
async fn after_a_denial_the_same_tunnel_is_refused_for_a_minute_then_prompts_again() {
    assert_eq!(DENIAL_COOLDOWN, Duration::from_secs(60));
    let fx = Fx::new("ok");
    let mut op = fx.operator("c1", &[CAP]);

    let h = fx.begin("production-portal-read");
    settle().await;
    let rid = only_sheet(&op.drain());
    assert!(fx.broker.answer(PeerTrust::OperatorApp, "c1", &rid, false));
    assert_eq!(h.await.unwrap(), Err(TunnelRefusal::Denied));
    op.drain();

    assert_eq!(
        fx.open("production-portal-read").await,
        Err(TunnelRefusal::RequestCooldown)
    );
    assert!(op.drain().is_empty(), "no sheet during the cooldown");

    // Another tunnel is not affected; deny it too.
    let other = fx.begin("production-reports-read");
    settle().await;
    let rid = only_sheet(&op.drain());
    assert!(fx.broker.answer(PeerTrust::OperatorApp, "c1", &rid, false));
    assert_eq!(other.await.unwrap(), Err(TunnelRefusal::Denied));
    op.drain();

    tokio::time::advance(Duration::from_secs(58)).await;
    assert_eq!(
        fx.open("production-portal-read").await,
        Err(TunnelRefusal::RequestCooldown),
        "58 s on"
    );
    tokio::time::advance(Duration::from_secs(3)).await;

    let again = fx.begin("production-portal-read");
    settle().await;
    let rid = only_sheet(&op.drain());
    assert!(fx.broker.answer(PeerTrust::OperatorApp, "c1", &rid, false));
    assert_eq!(again.await.unwrap(), Err(TunnelRefusal::Denied));
    assert!(
        fx.audit
            .refusal_codes()
            .iter()
            .filter(|c| *c == "request_cooldown")
            .count()
            >= 2
    );
    assert_eq!(TunnelRefusal::RequestCooldown.code(), "request_cooldown");
    fx.assert_cli_never_started("only denials");
}

#[tokio::test(start_paused = true)]
async fn after_an_unanswered_prompt_the_same_tunnel_is_refused_for_five_minutes_then_prompts_again()
{
    assert_eq!(TIMEOUT_COOLDOWN, Duration::from_secs(300));
    let fx = Fx::new("ok");
    let mut op = fx.operator("c1", &[CAP]);

    let h = fx.begin("production-portal-read");
    settle().await;
    only_sheet(&op.drain());
    tokio::time::advance(PROMPT_TIMEOUT + Duration::from_secs(1)).await;
    assert_eq!(h.await.unwrap(), Err(TunnelRefusal::TimedOut));
    assert_eq!(fx.audit.of("env_tunnel_timed_out").len(), 1);
    op.drain();

    assert_eq!(
        fx.open("production-portal-read").await,
        Err(TunnelRefusal::RequestCooldown)
    );
    assert!(op.drain().is_empty(), "no sheet during the cooldown");

    // Another tunnel is not affected.
    let other = fx.begin("production-reports-read");
    settle().await;
    let rid = only_sheet(&op.drain());
    assert!(fx.broker.answer(PeerTrust::OperatorApp, "c1", &rid, false));
    assert_eq!(other.await.unwrap(), Err(TunnelRefusal::Denied));
    op.drain();

    // Well past the denial cooldown, still inside the timeout one.
    tokio::time::advance(Duration::from_secs(290)).await;
    assert_eq!(
        fx.open("production-portal-read").await,
        Err(TunnelRefusal::RequestCooldown),
        "290 s on"
    );
    assert!(op.drain().is_empty());
    tokio::time::advance(Duration::from_secs(11)).await;

    let again = fx.begin("production-portal-read");
    settle().await;
    let rid = only_sheet(&op.drain());
    assert!(fx.broker.answer(PeerTrust::OperatorApp, "c1", &rid, false));
    assert_eq!(again.await.unwrap(), Err(TunnelRefusal::Denied));
    fx.assert_cli_never_started("nothing was approved");
}

#[tokio::test(start_paused = true)]
async fn a_requester_that_leaves_its_prompt_is_refused_for_a_minute_then_prompts_again() {
    let fx = Fx::new("ok");
    let mut op = fx.operator("c1", &[CAP]);
    let (gone_tx, gone_rx) = oneshot::channel::<()>();
    let broker = Arc::clone(&fx.broker);
    let h = tokio::spawn(async move {
        broker
            .open_until(request("production-portal-read"), async {
                let _ = gone_rx.await;
            })
            .await
    });
    settle().await;
    only_sheet(&op.drain());
    gone_tx.send(()).unwrap();
    assert_eq!(h.await.unwrap(), Err(TunnelRefusal::RequesterGone));
    op.drain();

    assert_eq!(
        fx.open("production-portal-read").await,
        Err(TunnelRefusal::RequestCooldown)
    );
    assert!(op.drain().is_empty(), "no sheet during the cooldown");

    tokio::time::advance(Duration::from_secs(58)).await;
    assert_eq!(
        fx.open("production-portal-read").await,
        Err(TunnelRefusal::RequestCooldown),
        "58 s on"
    );
    tokio::time::advance(Duration::from_secs(3)).await;

    let again = fx.begin("production-portal-read");
    settle().await;
    let rid = only_sheet(&op.drain());
    assert!(fx.broker.answer(PeerTrust::OperatorApp, "c1", &rid, false));
    assert_eq!(again.await.unwrap(), Err(TunnelRefusal::Denied));
    fx.assert_cli_never_started("nothing was approved");
}

// ── G2-8: reload ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_preview_shows_closed_facts_and_never_an_account_host_target_path_or_url() {
    let fx = Fx::new("ok");
    let msg = fx
        .broker
        .preview(PeerTrust::OperatorApp, "c1")
        .expect("a preview");
    let v = j(&msg);
    assert_eq!(v["type"], "env_policy_preview");
    assert_eq!(v["state"], "loaded");
    assert!(v.get("reason").is_none() || v["reason"].is_null());
    assert!(!v["preview_id"].as_str().unwrap().is_empty());
    let tunnels = v["tunnels"].as_array().unwrap();
    assert_eq!(tunnels.len(), 6);
    let prod = tunnels
        .iter()
        .find(|t| t["id"] == "production-portal-read")
        .unwrap();
    assert_eq!(prod["class"], "production");
    assert_eq!(prod["access"], "read");
    assert_eq!(prod["host_class"], "portal database");
    assert_eq!(prod["ttl_secs"], 900);
    let launchers = v["launchers"].as_array().unwrap();
    assert_eq!(launchers.len(), 1);
    assert_eq!(launchers[0]["name"], "staging-db");
    assert_eq!(
        launchers[0]["hash_changed"], false,
        "same pin as the loaded policy"
    );
    assert_eq!(launchers[0]["tunnels"].as_array().unwrap().len(), 5);

    let text = v.to_string();
    let mut never: Vec<String> = SECRETS.iter().map(|s| (*s).to_owned()).collect();
    never.push(fx.launcher.display().to_string());
    never.push(fx.policy_path.display().to_string());
    never.push(fx.dir.path().display().to_string());
    never.push("awsapps".into());
    for secret in never {
        assert!(
            !text.contains(&secret),
            "the preview leaks {secret}:\n{text}"
        );
    }
}

#[tokio::test]
async fn a_preview_says_which_launcher_pins_changed_and_changes_nothing_by_itself() {
    let fx = Fx::new("ok");
    let before = fx.broker.policy_state();
    fx.write_spec(&Spec {
        pin: Some("f".repeat(64)),
        ..Spec::default()
    });
    let v = j(&fx.broker.preview(PeerTrust::OperatorApp, "c1").unwrap());
    assert_eq!(v["launchers"][0]["hash_changed"], true);
    assert_eq!(fx.broker.policy_state(), before, "a preview loads nothing");
}

// What a preview says CHANGED (not merely what the file holds): every entry is
// marked against the policy the daemon holds now, so an edit that only moves a
// launcher's grants, a read-only attestation, a target or the watcher cannot
// read the same as no edit at all.

fn preview_json(fx: &Fx) -> Value {
    j(&fx
        .broker
        .preview(PeerTrust::OperatorApp, "c1")
        .expect("a preview"))
}

fn entry<'a>(v: &'a Value, list: &str, key: &str, id: &str) -> &'a Value {
    v[list]
        .as_array()
        .unwrap_or_else(|| panic!("no `{list}` array in {v}"))
        .iter()
        .find(|e| e[key] == id)
        .unwrap_or_else(|| panic!("no {id} in `{list}` of {v}"))
}

fn tunnel<'a>(v: &'a Value, id: &str) -> &'a Value {
    entry(v, "tunnels", "id", id)
}

fn launcher<'a>(v: &'a Value, name: &str) -> &'a Value {
    entry(v, "launchers", "name", name)
}

/// The names in an entry's `changed` array (empty when the key is absent).
fn marks(e: &Value) -> Vec<String> {
    e.get("changed")
        .map(|c| {
            c.as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// Nothing but closed facts: no account, host, role, bastion, URL or path.
fn assert_frame_is_closed(fx: &Fx, v: &Value) {
    let text = v.to_string();
    let mut never: Vec<String> = SECRETS.iter().map(|s| (*s).to_owned()).collect();
    never.push(fx.launcher.display().to_string());
    never.push(fx.policy_path.display().to_string());
    never.push(fx.dir.path().display().to_string());
    never.push("awsapps".into());
    for secret in never {
        assert!(
            !text.contains(&secret),
            "the preview leaks {secret}:\n{text}"
        );
    }
}

fn assert_unchanged_but(v: &Value, changed_tunnels: &[&str], changed_launchers: &[&str]) {
    for t in v["tunnels"].as_array().unwrap() {
        let id = t["id"].as_str().unwrap();
        if !changed_tunnels.contains(&id) {
            assert_eq!(t["change"], "unchanged", "{id} in {v}");
            assert!(t.get("changed").is_none(), "{id} in {v}");
        }
    }
    for l in v["launchers"].as_array().unwrap() {
        let name = l["name"].as_str().unwrap();
        if !changed_launchers.contains(&name) {
            assert_eq!(l["change"], "unchanged", "{name} in {v}");
            assert!(l.get("changed").is_none(), "{name} in {v}");
        }
    }
}

#[tokio::test]
async fn a_preview_of_a_file_that_was_only_rewritten_marks_everything_unchanged() {
    let fx = Fx::new("ok");
    let text = fx.spec_text(&Spec::default());
    // Comments and blank lines only.
    fx.write_policy(&format!(
        "# reviewed\n\n{}\n\n# end\n",
        text.replace('\n', "\n\n")
    ));
    let v = preview_json(&fx);
    assert_eq!(v["state"], "loaded");
    assert_eq!(v["current"], "loaded", "the daemon holds a policy now");
    assert_eq!(v["tunnels"].as_array().unwrap().len(), 6);
    assert_unchanged_but(&v, &[], &[]);
    for key in ["removed_tunnels", "removed_launchers", "settings_changed"] {
        assert!(v.get(key).is_none(), "{key} is absent when empty: {v}");
    }
    assert_eq!(v["watcher"], "enforce");
    // Every entry says whether it attests a read-only database user.
    assert_eq!(tunnel(&v, "staging-portal-read")["read_only_db_user"], true);
    assert_eq!(
        tunnel(&v, "staging-portal-write")["read_only_db_user"],
        false
    );
    assert_eq!(launcher(&v, "staging-db")["hash_changed"], false);
    assert_frame_is_closed(&fx, &v);
}

#[tokio::test]
async fn a_preview_shows_a_launcher_granted_another_tunnel_on_both_the_launcher_and_the_tunnel() {
    let fx = Fx::new("ok");
    fx.write_spec(&Spec {
        grant: vec![RESTRICTED],
        ..Spec::default()
    });
    let v = preview_json(&fx);
    let l = launcher(&v, "staging-db");
    assert_eq!(l["change"], "changed");
    assert_eq!(marks(l), ["tunnels"]);
    assert_eq!(l["hash_changed"], false, "the script is the same");
    assert_eq!(
        l["tunnels"].as_array().unwrap().len(),
        6,
        "the ids it can open are listed"
    );
    let t = tunnel(&v, RESTRICTED);
    assert_eq!(t["change"], "changed");
    assert_eq!(marks(t), ["launcher_set"]);
    assert_unchanged_but(&v, &[RESTRICTED], &["staging-db"]);
    assert!(v.get("settings_changed").is_none());
    assert_frame_is_closed(&fx, &v);
}

#[tokio::test]
async fn a_preview_shows_a_flipped_read_only_user_attestation_on_that_tunnel_only() {
    let fx = Fx::new("ok");
    fx.write_spec(&Spec {
        flip_read_only: vec!["staging-portal-read"],
        ..Spec::default()
    });
    let v = preview_json(&fx);
    let t = tunnel(&v, "staging-portal-read");
    assert_eq!(t["change"], "changed");
    assert_eq!(marks(t), ["read_only_db_user"]);
    assert_eq!(t["read_only_db_user"], false, "the candidate's value");
    assert_unchanged_but(&v, &["staging-portal-read"], &[]);
    assert!(v.get("settings_changed").is_none());
}

#[tokio::test]
async fn a_preview_shows_a_repointed_tunnel_as_changed_without_saying_where_it_points() {
    let fx = Fx::new("ok");
    fx.write_spec(&Spec {
        repoint: vec!["staging-portal-read"],
        ..Spec::default()
    });
    let v = preview_json(&fx);
    let t = tunnel(&v, "staging-portal-read");
    assert_eq!(t["change"], "changed");
    assert_eq!(marks(t), ["target"]);
    assert_unchanged_but(&v, &["staging-portal-read"], &[]);
    // The new account and host are exactly what must not be shown.
    assert_frame_is_closed(&fx, &v);
    let text = v.to_string();
    assert!(!text.contains("000000000002") && !text.contains("db-new.example.internal"));
}

#[tokio::test]
async fn a_preview_shows_a_watcher_set_to_observe_as_a_setting_change_with_the_new_mode() {
    let fx = Fx::new("ok");
    fx.write_spec(&Spec {
        watcher: Some("observe"),
        ..Spec::default()
    });
    let v = preview_json(&fx);
    assert_eq!(v["watcher"], "observe");
    assert_eq!(v["settings_changed"], json!(["watcher"]));
    assert_unchanged_but(&v, &[], &[]);
    for key in ["removed_tunnels", "removed_launchers"] {
        assert!(v.get(key).is_none(), "{key}: {v}");
    }
}

#[tokio::test]
async fn a_preview_lists_an_omitted_tunnel_as_removed_with_its_old_closed_facts() {
    let fx = Fx::new("ok");
    fx.write_spec(&Spec {
        omit: vec!["staging-reports-read"],
        ..Spec::default()
    });
    let v = preview_json(&fx);
    assert_eq!(v["tunnels"].as_array().unwrap().len(), 5);
    assert!(v["tunnels"]
        .as_array()
        .unwrap()
        .iter()
        .all(|t| t["id"] != "staging-reports-read"));
    let removed = v["removed_tunnels"].as_array().unwrap();
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0]["id"], "staging-reports-read");
    assert_eq!(removed[0]["change"], "removed");
    assert_eq!(removed[0]["class"], "staging");
    assert_eq!(removed[0]["access"], "read");
    assert_eq!(removed[0]["host_class"], "reports database");
    assert_eq!(removed[0]["ttl_secs"], 7200);
    assert_eq!(removed[0]["read_only_db_user"], true);
    assert!(removed[0].get("changed").is_none());
    // The launcher lost a tunnel.
    let l = launcher(&v, "staging-db");
    assert_eq!(l["change"], "changed");
    assert_eq!(marks(l), ["tunnels"]);
    assert_unchanged_but(&v, &[], &["staging-db"]);
    assert_frame_is_closed(&fx, &v);
}

#[tokio::test]
async fn a_preview_lists_a_launcher_dropped_from_the_file_as_removed() {
    let fx = Fx::new("ok");
    let text = fx.spec_text(&Spec::default());
    let (head, rest) = text
        .split_once("\n[[launcher]]")
        .expect("a launcher section");
    let (_, ports) = rest.split_once("\n[ports]").expect("a ports section");
    fx.write_policy(&format!("{head}\n[ports]{ports}"));
    let v = preview_json(&fx);
    assert_eq!(v["state"], "loaded");
    assert_eq!(v["launchers"], json!([]));
    let removed = v["removed_launchers"].as_array().unwrap();
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0]["name"], "staging-db");
    assert_eq!(removed[0]["change"], "removed");
    assert_eq!(removed[0]["hash_changed"], false);
    assert_eq!(removed[0]["tunnels"].as_array().unwrap().len(), 5);
    // No launcher lists them any more.
    assert_eq!(marks(tunnel(&v, "staging-portal-read")), ["launcher_set"]);
    assert_frame_is_closed(&fx, &v);
}

#[tokio::test]
async fn a_preview_when_no_policy_is_loaded_marks_everything_added() {
    let fx = Fx::build("ok", Policy::Absent, false);
    fx.write_spec(&Spec::default());
    let v = preview_json(&fx);
    assert_eq!(v["state"], "loaded");
    assert_eq!(v["current"], "absent");
    assert_eq!(v["tunnels"].as_array().unwrap().len(), 6);
    for t in v["tunnels"].as_array().unwrap() {
        assert_eq!(t["change"], "added", "{t}");
        assert!(t.get("changed").is_none(), "{t}");
    }
    assert_eq!(launcher(&v, "staging-db")["change"], "added");
    assert_eq!(v["watcher"], "enforce");
    for key in ["removed_tunnels", "removed_launchers", "settings_changed"] {
        assert!(v.get(key).is_none(), "{key}: {v}");
    }
    assert_frame_is_closed(&fx, &v);
}

#[tokio::test]
async fn a_preview_when_the_held_policy_was_rejected_says_so_and_marks_everything_added() {
    let fx = Fx::new("ok");
    fx.write_policy("not toml [");
    let p = preview_json(&fx);
    fx.broker
        .confirm_reload(
            PeerTrust::OperatorApp,
            "c1",
            p["preview_id"].as_str().unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(fx.broker.policy_state().code(), "rejected");

    fx.write_spec(&Spec::default());
    let v = preview_json(&fx);
    assert_eq!(v["current"], "rejected");
    assert!(v["tunnels"]
        .as_array()
        .unwrap()
        .iter()
        .all(|t| t["change"] == "added"));
}

#[tokio::test]
async fn a_preview_of_a_file_that_would_not_load_lists_every_held_entry_as_removed() {
    let fx = Fx::new("ok");
    for (what, candidate_state) in [("unparseable", "rejected"), ("deleted", "absent")] {
        if what == "deleted" {
            std::fs::remove_file(&fx.policy_path).unwrap();
        } else {
            fx.write_policy("not toml [");
        }
        let v = preview_json(&fx);
        assert_eq!(v["state"], candidate_state, "{what}");
        assert_eq!(
            v["current"], "loaded",
            "{what}: the daemon still holds a policy"
        );
        assert_eq!(v["tunnels"], json!([]), "{what}");
        assert_eq!(v["launchers"], json!([]), "{what}");
        assert_eq!(
            v["removed_tunnels"].as_array().unwrap().len(),
            6,
            "{what}: everything it holds would go"
        );
        assert!(v["removed_tunnels"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["change"] == "removed"));
        assert_eq!(
            v["removed_launchers"].as_array().unwrap().len(),
            1,
            "{what}"
        );
        assert!(
            v.get("watcher").is_none(),
            "{what}: no candidate, no watcher"
        );
        assert!(v.get("settings_changed").is_none(), "{what}");
        assert_frame_is_closed(&fx, &v);
    }
}

#[tokio::test]
async fn confirming_a_preview_from_the_same_connection_loads_what_it_showed() {
    let fx = Fx::build("ok", Policy::Absent, false);
    assert_eq!(fx.broker.policy_state(), PolicyState::Absent);
    assert_eq!(
        fx.open("staging-portal-read").await,
        Err(TunnelRefusal::PolicyAbsent)
    );

    fx.write_spec(&Spec::default());
    let preview = j(&fx.broker.preview(PeerTrust::OperatorApp, "c1").unwrap());
    assert_eq!(preview["state"], "loaded");
    assert_eq!(
        fx.broker.policy_state(),
        PolicyState::Absent,
        "not until it is confirmed"
    );

    let pid = preview["preview_id"].as_str().unwrap();
    let reply = j(&fx
        .broker
        .confirm_reload(PeerTrust::OperatorApp, "c1", pid)
        .await
        .unwrap());
    assert_eq!(reply["type"], "env_policy_state");
    assert_eq!(reply["state"], "loaded");
    assert!(reply.get("refused").is_none() || reply["refused"].is_null());
    assert!(matches!(fx.broker.policy_state(), PolicyState::Loaded(_)));

    // And the loaded policy works.
    let o = fx.open_ok("staging-portal-read").await;
    assert!(listening(o.port));
    fx.broker.shutdown().await;

    // Audit: previewed, confirmed, loaded.
    assert_eq!(
        fx.audit.of("env_policy_reload_previewed")[0]["approver"],
        "operator_app:c1"
    );
    assert_eq!(
        fx.audit.of("env_policy_reload_confirmed")[0]["approver"],
        "operator_app:c1"
    );
    assert_eq!(fx.audit.of("env_policy_loaded").len(), 1);

    // A preview is good once.
    let again = j(&fx
        .broker
        .confirm_reload(PeerTrust::OperatorApp, "c1", pid)
        .await
        .unwrap());
    assert_eq!(again["refused"], "preview_unknown");
}

#[tokio::test]
async fn a_preview_confirmed_from_another_connection_or_unknown_changes_nothing() {
    let fx = Fx::build("ok", Policy::Absent, false);
    fx.write_spec(&Spec::default());
    let preview = j(&fx.broker.preview(PeerTrust::OperatorApp, "c1").unwrap());
    let pid = preview["preview_id"].as_str().unwrap();

    let other = j(&fx
        .broker
        .confirm_reload(PeerTrust::OperatorApp, "c2", pid)
        .await
        .unwrap());
    assert_eq!(other["type"], "env_policy_state");
    assert_eq!(other["refused"], "preview_unknown");
    assert_eq!(other["state"], "absent", "it reports what the daemon holds");
    assert_eq!(fx.broker.policy_state(), PolicyState::Absent);

    let unknown = j(&fx
        .broker
        .confirm_reload(PeerTrust::OperatorApp, "c1", "no-such-preview")
        .await
        .unwrap());
    assert_eq!(unknown["refused"], "preview_unknown");
    assert_eq!(fx.broker.policy_state(), PolicyState::Absent);
    assert!(fx.audit.of("env_policy_reload_confirmed").is_empty());
}

#[tokio::test]
async fn a_preview_dies_with_the_connection_that_asked_for_it() {
    let fx = Fx::build("ok", Policy::Absent, false);
    fx.write_spec(&Spec::default());
    let _op = fx.operator("c1", &[CAP]);
    let preview = j(&fx.broker.preview(PeerTrust::OperatorApp, "c1").unwrap());
    let pid = preview["preview_id"].as_str().unwrap();
    fx.broker.remove_operator("c1");
    let r = j(&fx
        .broker
        .confirm_reload(PeerTrust::OperatorApp, "c1", pid)
        .await
        .unwrap());
    assert_eq!(r["refused"], "preview_unknown");
    assert_eq!(fx.broker.policy_state(), PolicyState::Absent);
}

#[tokio::test(start_paused = true)]
async fn a_preview_expires_after_120_seconds_but_not_before() {
    assert_eq!(PREVIEW_WINDOW, Duration::from_secs(120));
    let fx = Fx::build("ok", Policy::Absent, false);
    fx.write_spec(&Spec::default());

    let early = j(&fx.broker.preview(PeerTrust::OperatorApp, "c1").unwrap());
    tokio::time::advance(Duration::from_secs(119)).await;
    let r = j(&fx
        .broker
        .confirm_reload(
            PeerTrust::OperatorApp,
            "c1",
            early["preview_id"].as_str().unwrap(),
        )
        .await
        .unwrap());
    assert_eq!(r["state"], "loaded", "119 s is inside the window");
    assert!(r.get("refused").is_none() || r["refused"].is_null());

    // A second reload, left too long.
    fx.write_spec(&Spec {
        ttl: vec![("staging-portal-read", 1000)],
        ..Spec::default()
    });
    let late = j(&fx.broker.preview(PeerTrust::OperatorApp, "c1").unwrap());
    let before = fx.broker.policy_state();
    tokio::time::advance(Duration::from_secs(121)).await;
    let r = j(&fx
        .broker
        .confirm_reload(
            PeerTrust::OperatorApp,
            "c1",
            late["preview_id"].as_str().unwrap(),
        )
        .await
        .unwrap());
    assert_eq!(r["refused"], "preview_expired");
    assert_eq!(fx.broker.policy_state(), before);
}

#[tokio::test]
async fn a_policy_file_that_changed_after_the_preview_is_refused_preview_stale() {
    let fx = Fx::build("ok", Policy::Absent, false);
    fx.write_spec(&Spec::default());
    let preview = j(&fx.broker.preview(PeerTrust::OperatorApp, "c1").unwrap());
    // Someone edits the file between the click that previewed it and the one that confirms.
    fx.write_spec(&Spec {
        ttl: vec![("staging-portal-read", 1000)],
        ..Spec::default()
    });
    let r = j(&fx
        .broker
        .confirm_reload(
            PeerTrust::OperatorApp,
            "c1",
            preview["preview_id"].as_str().unwrap(),
        )
        .await
        .unwrap());
    assert_eq!(r["refused"], "preview_stale");
    assert_eq!(
        fx.broker.policy_state(),
        PolicyState::Absent,
        "nothing was loaded"
    );

    // A fresh preview of what is there now is confirmable.
    let fresh = j(&fx.broker.preview(PeerTrust::OperatorApp, "c1").unwrap());
    let r = j(&fx
        .broker
        .confirm_reload(
            PeerTrust::OperatorApp,
            "c1",
            fresh["preview_id"].as_str().unwrap(),
        )
        .await
        .unwrap());
    assert_eq!(r["state"], "loaded");
}

#[tokio::test]
async fn nobody_but_the_operator_app_can_preview_or_confirm_a_reload() {
    let fx = Fx::build("ok", Policy::Absent, false);
    fx.write_spec(&Spec::default());
    let real = j(&fx.broker.preview(PeerTrust::OperatorApp, "c1").unwrap());
    let pid = real["preview_id"].as_str().unwrap();
    for trust in [PeerTrust::LocalOther, PeerTrust::Tcp, PeerTrust::Paired] {
        assert!(
            fx.broker.preview(trust, "c1").is_none(),
            "{trust:?} previewed"
        );
        assert!(
            fx.broker.confirm_reload(trust, "c1", pid).await.is_none(),
            "{trust:?} confirmed a real preview id"
        );
    }
    assert_eq!(fx.broker.policy_state(), PolicyState::Absent);
    // The real preview survived the attempts.
    let r = j(&fx
        .broker
        .confirm_reload(PeerTrust::OperatorApp, "c1", pid)
        .await
        .unwrap());
    assert_eq!(r["state"], "loaded");
}

// ── G2-9: audit ──────────────────────────────────────────────────────────────

const ENVELOPE: [&str; 4] = ["v", "id", "ts", "event"];
const FACTS: [&str; 7] = [
    "tunnel_id",
    "class",
    "access",
    "host_class",
    "ttl_secs",
    "launcher",
    "focus_tag",
];
const ALL_KINDS: [&str; 12] = [
    "env_policy_loaded",
    "env_policy_rejected",
    "env_policy_reload_previewed",
    "env_policy_reload_confirmed",
    "env_tunnel_requested",
    "env_tunnel_auto_allowed",
    "env_tunnel_approved",
    "env_tunnel_denied",
    "env_tunnel_timed_out",
    "env_tunnel_refused",
    "env_tunnel_opened",
    "env_tunnel_closed",
];

/// `(required, optional)` keys beyond the envelope for an event kind.
fn shape(kind: &str) -> (Vec<&'static str>, Vec<&'static str>) {
    let base = ["tunnel_id", "class", "access", "host_class", "ttl_secs"];
    let with = |extra: &[&'static str], req: &[&'static str]| {
        let mut required = req.to_vec();
        required.extend_from_slice(extra);
        let optional: Vec<&'static str> = FACTS
            .iter()
            .copied()
            .filter(|f| !required.contains(f))
            .collect();
        (required, optional)
    };
    match kind {
        "env_policy_loaded" => (vec![], vec![]),
        "env_policy_rejected" => (vec!["reason"], vec![]),
        "env_policy_reload_previewed" => (vec!["approver"], vec![]),
        "env_policy_reload_confirmed" => (vec!["approver"], vec!["reason"]),
        "env_tunnel_requested" | "env_tunnel_auto_allowed" | "env_tunnel_timed_out" => {
            with(&[], &base[..])
        }
        "env_tunnel_approved" | "env_tunnel_denied" => with(&["approver"], &base[..]),
        "env_tunnel_opened" => with(&[], &[&base[..], &["launcher"][..]].concat()),
        "env_tunnel_closed" => with(&["reason"], &[&base[..], &["launcher"][..]].concat()),
        // Refused before the entry is known (a malformed or unknown id) has no facts.
        "env_tunnel_refused" => with(&["code"], &[]),
        other => panic!("not an environment event: {other}"),
    }
}

fn check_shape(line: &Value) -> Result<(), String> {
    let obj = line.as_object().ok_or("not an object")?;
    let kind = obj.get("event").and_then(Value::as_str).ok_or("no event")?;
    let (required, optional) = shape(kind);
    let mut allowed: Vec<&str> = ENVELOPE.to_vec();
    allowed.extend(&required);
    allowed.extend(&optional);
    for key in ENVELOPE.iter().chain(required.iter()) {
        if !obj.contains_key(*key) {
            return Err(format!("{kind}: missing {key} in {line}"));
        }
    }
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("{kind}: unexpected key {key} in {line}"));
        }
    }
    if let Some(a) = obj.get("approver") {
        if !a.as_str().is_some_and(|s| s.starts_with("operator_app:")) {
            return Err(format!(
                "{kind}: approver is not operator_app:<conn>: {line}"
            ));
        }
    }
    if let Some(c) = obj.get("class") {
        if c != "staging" && c != "production" {
            return Err(format!("{kind}: class {c}"));
        }
    }
    if let Some(a) = obj.get("access") {
        if a != "read" && a != "write" {
            return Err(format!("{kind}: access {a}"));
        }
    }
    Ok(())
}

fn full_facts() -> EnvTunnelFacts {
    EnvTunnelFacts {
        tunnel_id: Some("production-portal-read".into()),
        class: Some("production".into()),
        access: Some("read".into()),
        host_class: Some("portal database".into()),
        ttl_secs: Some(900),
        launcher: Some("staging-db".into()),
        focus_tag: Some("cody-fixture".into()),
    }
}

fn every_event() -> Vec<Event> {
    let f = full_facts;
    let a = || "operator_app:c1".to_owned();
    vec![
        Event::EnvPolicyLoaded {},
        Event::EnvPolicyRejected {
            reason: "symlink".into(),
        },
        Event::EnvPolicyReloadPreviewed { approver: a() },
        Event::EnvPolicyReloadConfirmed {
            approver: a(),
            reason: Some("parse_error".into()),
        },
        Event::EnvPolicyReloadConfirmed {
            approver: a(),
            reason: None,
        },
        Event::EnvTunnelRequested { facts: f() },
        Event::EnvTunnelAutoAllowed { facts: f() },
        Event::EnvTunnelApproved {
            facts: f(),
            approver: a(),
        },
        Event::EnvTunnelDenied {
            facts: f(),
            approver: a(),
        },
        Event::EnvTunnelTimedOut { facts: f() },
        Event::EnvTunnelRefused {
            facts: f(),
            code: "limit_reached".into(),
        },
        Event::EnvTunnelRefused {
            facts: EnvTunnelFacts::default(),
            code: "unknown_tunnel".into(),
        },
        Event::EnvTunnelOpened { facts: f() },
        Event::EnvTunnelClosed {
            facts: f(),
            reason: "ttl".into(),
        },
    ]
}

#[test]
fn each_environment_event_serialises_to_the_envelope_plus_its_own_fields_and_nothing_else() {
    let mut kinds = std::collections::HashSet::new();
    for event in every_event() {
        let entry = Entry::new(event, fixed_now());
        let line = serde_json::to_value(&entry).unwrap();
        check_shape(&line).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(line["v"], 1);
        assert_eq!(line["event"], entry.event.kind());
        kinds.insert(entry.event.kind().to_owned());
        for never in [
            "request_id",
            "tag",
            "session_id",
            "tool_use_id",
            "agent",
            "subagent",
        ] {
            assert!(
                line.get(never).is_none(),
                "{never} is not part of an environment event"
            );
        }
        // The line reads back as the same entry.
        let back: Entry = serde_json::from_str(&line.to_string()).expect("an audit line parses");
        assert_eq!(back, entry);
    }
    let all: std::collections::HashSet<String> =
        ALL_KINDS.iter().map(|k| (*k).to_owned()).collect();
    assert_eq!(kinds, all, "every environment event kind is covered");
}

#[test]
fn a_refusal_before_the_tunnel_is_known_carries_no_facts() {
    let entry = Entry::new(
        Event::EnvTunnelRefused {
            facts: EnvTunnelFacts::default(),
            code: "policy_absent".into(),
        },
        fixed_now(),
    );
    let line = serde_json::to_value(&entry).unwrap();
    let mut keys: Vec<&str> = line
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["code", "event", "id", "ts", "v"]);
}

/// Drive the broker through every environment event, on the paused clock.
async fn drive_every_event(fx: &Fx) {
    let mut op = fx.operator("c1", &[CAP]);

    // requested, auto_allowed, opened, closed
    fx.open_ok("staging-portal-read").await;
    fx.broker.close("staging-portal-read").await.unwrap();

    // requested, approved, opened; then closed at shutdown-like reason `closed`
    fx.open_approved(&mut op, "production-portal-read").await;
    fx.broker.close("production-portal-read").await.unwrap();

    // requested, denied; then refused (cooldown)
    let h = fx.begin("production-reports-read");
    settle().await;
    let rid = only_sheet(&op.drain());
    assert!(fx.broker.answer(PeerTrust::OperatorApp, "c1", &rid, false));
    assert_eq!(h.await.unwrap(), Err(TunnelRefusal::Denied));
    assert_eq!(
        fx.open("production-reports-read").await,
        Err(TunnelRefusal::RequestCooldown)
    );

    // requested, timed_out
    let h = fx.begin("staging-portal-write");
    settle().await;
    only_sheet(&op.drain());
    tokio::time::advance(PROMPT_TIMEOUT + Duration::from_secs(1)).await;
    assert_eq!(h.await.unwrap(), Err(TunnelRefusal::TimedOut));

    // refused with no facts but the id
    assert_eq!(
        fx.open("no-such-tunnel").await,
        Err(TunnelRefusal::UnknownTunnel)
    );

    // previewed, confirmed with a rejected file (rejected), then a good one (loaded)
    fx.write_policy("not toml [");
    let p = j(&fx.broker.preview(PeerTrust::OperatorApp, "c1").unwrap());
    fx.broker
        .confirm_reload(
            PeerTrust::OperatorApp,
            "c1",
            p["preview_id"].as_str().unwrap(),
        )
        .await
        .unwrap();
    fx.write_spec(&Spec::default());
    let p = j(&fx.broker.preview(PeerTrust::OperatorApp, "c1").unwrap());
    fx.broker
        .confirm_reload(
            PeerTrust::OperatorApp,
            "c1",
            p["preview_id"].as_str().unwrap(),
        )
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn the_broker_writes_every_environment_event_in_its_exact_shape_and_never_a_secret() {
    let fx = Fx::build("ok", Policy::Valid, true);
    drive_every_event(&fx).await;

    let entries = fx.audit.all();
    let mut seen = std::collections::HashSet::new();
    for line in &entries {
        check_shape(line).unwrap_or_else(|e| panic!("{e}"));
        seen.insert(line["event"].as_str().unwrap().to_owned());
    }
    for kind in ALL_KINDS {
        assert!(
            seen.contains(kind),
            "the scenario never produced {kind}; saw {seen:?}"
        );
    }

    // A tunnel's own events carry what the prompt showed.
    let opened = &fx.audit.of("env_tunnel_opened")[0];
    assert_eq!(opened["launcher"], "staging-db");
    assert_eq!(opened["host_class"], "portal database");
    assert_eq!(
        fx.audit.of("env_tunnel_requested")[0]["focus_tag"],
        "cody-fixture"
    );

    // The on-disk log holds the same lines and none of the secrets.
    let mut on_disk = String::new();
    let mut files = 0;
    for entry in walk(&fx.dir.path().join("audit")) {
        on_disk.push_str(&std::fs::read_to_string(&entry).unwrap());
        files += 1;
    }
    assert!(files >= 1, "the audit log wrote a file");
    assert_eq!(
        on_disk.lines().filter(|l| !l.trim().is_empty()).count(),
        entries.len(),
        "one line per event"
    );
    let mut never: Vec<String> = SECRETS.iter().map(|s| (*s).to_owned()).collect();
    never.push(fx.launcher.display().to_string());
    never.push(fx.policy_path.display().to_string());
    never.push(fx.state_dir.display().to_string());
    never.push("awsapps".into());
    for secret in never {
        assert!(!on_disk.contains(&secret), "the audit log carries {secret}");
    }
    for line in on_disk.lines().filter(|l| !l.trim().is_empty()) {
        let v: Value = serde_json::from_str(line).expect("each line is JSON");
        check_shape(&v).unwrap_or_else(|e| panic!("{e}"));
    }
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

// ── G2-10: the wire ──────────────────────────────────────────────────────────

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/env_access")
}

const RID: &str = "6b0f3c1e-8a52-4d7e-9c41-2f5e7a9d0b13";
const PREVIEW_ID: &str = "0c9d2f64-51b7-4e0a-b3a8-7d1e6f4a2c95";

/// Every new frame, built from the typed message: file name (without
/// `.json`) and what serde produces for it.
fn typed_frames() -> Vec<(&'static str, Value)> {
    use nostromo::env_access::policy::{
        EntryChange, LauncherAspect, PolicySetting, TunnelAspect, WatcherMode,
    };
    use nostromo::env_access::{Access, EnvClass};
    use nostromo::ipc::protocol::{
        EnvPolicyPreviewLauncher, EnvPolicyPreviewTunnel, EnvTunnelListEntry,
    };
    let client = |m: ClientMsg| serde_json::to_value(m).unwrap();
    let server = |m: ServerMsg| serde_json::to_value(m).unwrap();
    vec![
        (
            "client-env-tunnel-confirm-answer",
            client(ClientMsg::EnvTunnelConfirmAnswer {
                request_id: RID.into(),
                approve: true,
            }),
        ),
        (
            "client-env-tunnel-open",
            client(ClientMsg::EnvTunnelOpen {
                tunnel_id: "staging-portal-read".into(),
            }),
        ),
        (
            "client-env-tunnel-close",
            client(ClientMsg::EnvTunnelClose {
                tunnel_id: "staging-portal-read".into(),
            }),
        ),
        ("client-env-tunnel-list", client(ClientMsg::EnvTunnelList)),
        (
            "client-env-policy-reload-preview",
            client(ClientMsg::EnvPolicyReloadPreview),
        ),
        (
            "client-env-policy-reload-confirm",
            client(ClientMsg::EnvPolicyReloadConfirm {
                preview_id: PREVIEW_ID.into(),
            }),
        ),
        (
            "server-env-tunnel-confirm-request",
            server(ServerMsg::EnvTunnelConfirmRequest {
                request_id: RID.into(),
                tunnel_id: "production-portal-read".into(),
                class: EnvClass::Production,
                access: Access::Read,
                host_class: "portal database".into(),
                launcher: "staging-db".into(),
                ttl_secs: 900,
                focus_tag: Some("cody-fixture".into()),
                expires_at: "2026-12-16T15:02:00Z".into(),
            }),
        ),
        (
            "server-env-tunnel-confirm-request-no-focus",
            server(ServerMsg::EnvTunnelConfirmRequest {
                request_id: RID.into(),
                tunnel_id: "staging-portal-write".into(),
                class: EnvClass::Staging,
                access: Access::Write,
                host_class: "portal database".into(),
                launcher: "staging-db".into(),
                ttl_secs: 1800,
                focus_tag: None,
                expires_at: "2026-12-16T15:02:00Z".into(),
            }),
        ),
        (
            "server-env-tunnel-resolved",
            server(ServerMsg::EnvTunnelResolved {
                request_id: RID.into(),
                outcome: "approved".into(),
            }),
        ),
        (
            "server-env-tunnel-opened",
            server(ServerMsg::EnvTunnelOpened {
                tunnel_id: "staging-portal-read".into(),
                port: 33101,
                expires_at: "2026-12-16T16:00:00Z".into(),
            }),
        ),
        (
            "server-env-tunnel-refused",
            server(ServerMsg::EnvTunnelRefused {
                code: "launcher_not_sanctioned".into(),
            }),
        ),
        (
            "server-env-tunnel-list",
            server(ServerMsg::EnvTunnelList {
                tunnels: vec![EnvTunnelListEntry {
                    tunnel_id: "staging-portal-read".into(),
                    class: EnvClass::Staging,
                    access: Access::Read,
                    host_class: "portal database".into(),
                    port: 33101,
                    expires_at: "2026-12-16T16:00:00Z".into(),
                }],
            }),
        ),
        (
            "server-env-policy-preview",
            server(ServerMsg::EnvPolicyPreview {
                preview_id: PREVIEW_ID.into(),
                state: "loaded".into(),
                reason: None,
                tunnels: vec![
                    EnvPolicyPreviewTunnel {
                        id: "staging-portal-read".into(),
                        class: EnvClass::Staging,
                        access: Access::Read,
                        host_class: "portal database".into(),
                        ttl_secs: 3600,
                        read_only_db_user: true,
                        change: Some(EntryChange::Unchanged),
                        changed: vec![],
                    },
                    EnvPolicyPreviewTunnel {
                        id: "staging-portal-write".into(),
                        class: EnvClass::Staging,
                        access: Access::Write,
                        host_class: "portal database".into(),
                        ttl_secs: 1800,
                        read_only_db_user: false,
                        change: Some(EntryChange::Changed),
                        changed: vec![TunnelAspect::ReadOnlyDbUser, TunnelAspect::Target],
                    },
                    EnvPolicyPreviewTunnel {
                        id: "production-portal-read".into(),
                        class: EnvClass::Production,
                        access: Access::Read,
                        host_class: "portal database".into(),
                        ttl_secs: 900,
                        read_only_db_user: true,
                        change: Some(EntryChange::Added),
                        changed: vec![],
                    },
                ],
                launchers: vec![EnvPolicyPreviewLauncher {
                    name: "staging-db".into(),
                    tunnels: vec![
                        "staging-portal-read".into(),
                        "production-portal-read".into(),
                    ],
                    hash_changed: true,
                    change: Some(EntryChange::Changed),
                    changed: vec![LauncherAspect::Tunnels],
                }],
                current: Some("loaded".into()),
                removed_tunnels: vec![EnvPolicyPreviewTunnel {
                    id: "staging-reports-read".into(),
                    class: EnvClass::Staging,
                    access: Access::Read,
                    host_class: "reports database".into(),
                    ttl_secs: 7200,
                    read_only_db_user: true,
                    change: Some(EntryChange::Removed),
                    changed: vec![],
                }],
                removed_launchers: vec![],
                watcher: Some(WatcherMode::Observe),
                settings_changed: vec![PolicySetting::Watcher],
            }),
        ),
        (
            "server-env-policy-preview-first-load",
            server(ServerMsg::EnvPolicyPreview {
                preview_id: PREVIEW_ID.into(),
                state: "loaded".into(),
                reason: None,
                tunnels: vec![
                    EnvPolicyPreviewTunnel {
                        id: "staging-portal-read".into(),
                        class: EnvClass::Staging,
                        access: Access::Read,
                        host_class: "portal database".into(),
                        ttl_secs: 3600,
                        read_only_db_user: true,
                        change: Some(EntryChange::Added),
                        changed: vec![],
                    },
                    EnvPolicyPreviewTunnel {
                        id: "production-portal-read".into(),
                        class: EnvClass::Production,
                        access: Access::Read,
                        host_class: "portal database".into(),
                        ttl_secs: 900,
                        read_only_db_user: true,
                        change: Some(EntryChange::Added),
                        changed: vec![],
                    },
                ],
                launchers: vec![EnvPolicyPreviewLauncher {
                    name: "staging-db".into(),
                    tunnels: vec!["staging-portal-read".into()],
                    hash_changed: true,
                    change: Some(EntryChange::Added),
                    changed: vec![],
                }],
                current: Some("absent".into()),
                removed_tunnels: vec![],
                removed_launchers: vec![],
                watcher: Some(WatcherMode::Enforce),
                settings_changed: vec![],
            }),
        ),
        (
            "server-env-policy-state",
            server(ServerMsg::EnvPolicyState {
                state: "rejected".into(),
                reason: Some("parse_error".into()),
                refused: Some("preview_stale".into()),
                watcher: None,
            }),
        ),
        (
            "server-env-policy-state-loaded",
            server(ServerMsg::EnvPolicyState {
                state: "loaded".into(),
                reason: None,
                refused: None,
                watcher: None,
            }),
        ),
        (
            "server-env-tunnel-unsanctioned",
            server(ServerMsg::EnvTunnelUnsanctioned {
                kind: nostromo::env_access::watcher::TunnelKind::SsmStartSession,
                focus_tag: Some("cody-fixture".into()),
                action: nostromo::env_access::watcher::WatcherAction::Killed,
                count: 1,
            }),
        ),
        (
            "server-env-tunnel-unsanctioned-none",
            server(ServerMsg::EnvTunnelUnsanctioned {
                kind: nostromo::env_access::watcher::TunnelKind::SessionManagerPlugin,
                focus_tag: None,
                action: nostromo::env_access::watcher::WatcherAction::Seen,
                count: 1,
            }),
        ),
    ]
}

fn read_fixture(name: &str) -> Value {
    let path = fixture_dir().join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("{path:?} is missing ({e}); generate it with UPDATE_GOLDEN=1 cargo test --test env_access_tunnels")
    });
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{path:?} is not JSON: {e}"))
}

#[test]
fn the_golden_files_are_what_serde_produces_from_the_typed_messages() {
    // The Mac's contract tests read these files; after an intended change to a
    // frame, regenerate them with
    //   UPDATE_GOLDEN=1 cargo test --test env_access_tunnels
    // and review the diff.
    if std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1") {
        std::fs::create_dir_all(fixture_dir()).unwrap();
        for (name, value) in typed_frames() {
            let mut text = serde_json::to_string_pretty(&value).unwrap();
            text.push('\n');
            std::fs::write(fixture_dir().join(format!("{name}.json")), text).unwrap();
        }
        return;
    }
    for (name, value) in typed_frames() {
        assert_eq!(
            read_fixture(name),
            value,
            "{name}.json drifted from what serde produces; if the change is intended, regenerate with UPDATE_GOLDEN=1"
        );
    }
}

#[test]
fn every_golden_frame_round_trips_through_its_message_type() {
    let mut count = 0;
    for entry in std::fs::read_dir(fixture_dir()).expect("tests/fixtures/env_access exists") {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
        let want = read_fixture(&name);
        let back = if name.starts_with("client-") {
            let msg: ClientMsg = serde_json::from_value(want.clone())
                .unwrap_or_else(|e| panic!("{name} does not parse as a ClientMsg: {e}"));
            serde_json::to_value(&msg).unwrap()
        } else if name.starts_with("server-") {
            let msg: ServerMsg = serde_json::from_value(want.clone())
                .unwrap_or_else(|e| panic!("{name} does not parse as a ServerMsg: {e}"));
            serde_json::to_value(&msg).unwrap()
        } else {
            panic!("{name}: a fixture is client-… or server-…");
        };
        assert_eq!(back, want, "{name} does not round-trip");
        count += 1;
    }
    assert!(count >= 13, "only {count} golden frames found");
}

#[test]
fn the_golden_files_cover_every_new_message() {
    let tags: std::collections::HashSet<String> = typed_frames()
        .iter()
        .map(|(_, value)| value["type"].as_str().unwrap().to_owned())
        .collect();
    for want in [
        "env_tunnel_confirm_answer",
        "env_tunnel_open",
        "env_tunnel_close",
        "env_tunnel_list",
        "env_policy_reload_preview",
        "env_policy_reload_confirm",
        "env_tunnel_confirm_request",
        "env_tunnel_resolved",
        "env_tunnel_opened",
        "env_tunnel_refused",
        "env_policy_preview",
        "env_policy_state",
        "env_tunnel_unsanctioned",
    ] {
        assert!(tags.contains(want), "no golden frame for {want}");
    }
    // `env_tunnel_list` is both a client request and a server reply.
    assert_eq!(
        typed_frames()
            .iter()
            .filter(|(_, v)| v["type"] == "env_tunnel_list")
            .count(),
        2
    );
}

#[test]
fn optional_fields_that_are_absent_are_left_out_of_the_frame() {
    let loaded = serde_json::to_value(ServerMsg::EnvPolicyState {
        state: "loaded".into(),
        reason: None,
        refused: None,
        watcher: None,
    })
    .unwrap();
    assert_eq!(
        loaded,
        json!({"type": "env_policy_state", "state": "loaded"})
    );
    let no_focus = read_fixture("server-env-tunnel-confirm-request-no-focus");
    assert!(
        no_focus["focus_tag"].is_null(),
        "an unknown focus is an explicit null"
    );
}

#[test]
fn a_first_load_preview_frame_leaves_out_every_empty_change_key() {
    let frames = typed_frames();
    let (_, v) = frames
        .iter()
        .find(|(name, _)| *name == "server-env-policy-preview-first-load")
        .expect("a first-load preview golden frame");
    assert_eq!(v["current"], "absent");
    assert_eq!(v["watcher"], "enforce");
    for key in ["removed_tunnels", "removed_launchers", "settings_changed"] {
        assert!(v.get(key).is_none(), "{key} is left out when empty: {v}");
    }
    for t in v["tunnels"].as_array().unwrap() {
        assert_eq!(t["change"], "added");
        assert!(t.get("changed").is_none(), "{t}");
        assert!(t["read_only_db_user"].is_boolean(), "always sent: {t}");
    }
    assert!(v["launchers"][0].get("changed").is_none());
}

#[test]
fn a_preview_frame_from_a_daemon_that_predates_change_marks_still_parses() {
    let old = json!({
        "type": "env_policy_preview",
        "preview_id": PREVIEW_ID,
        "state": "loaded",
        "tunnels": [{
            "id": "staging-portal-read", "class": "staging", "access": "read",
            "host_class": "portal database", "ttl_secs": 3600
        }],
        "launchers": [{
            "name": "staging-db", "tunnels": ["staging-portal-read"], "hash_changed": false
        }]
    });
    let msg: ServerMsg = serde_json::from_value(old).expect("an old frame parses");
    let back = serde_json::to_value(&msg).unwrap();
    assert!(
        back.get("current").is_none(),
        "no state code was claimed: {back}"
    );
    assert!(back["tunnels"][0].get("change").is_none());
}

#[test]
fn a_tunnel_id_outside_the_allowed_alphabet_does_not_parse_as_a_wire_value() {
    use nostromo::env_access::TunnelId;
    let (long, too_long) = ("x".repeat(40), "x".repeat(41));
    for good in ["abc", "staging-portal-read", "a-1", long.as_str()] {
        assert!(TunnelId::parse(good).is_some(), "{good}");
    }
    for bad in [
        "",
        "ab",
        too_long.as_str(),
        "UPPER",
        "under_score",
        "dot.ted",
        "sp ace",
        "slash/es",
        "ünï",
    ] {
        assert!(TunnelId::parse(bad).is_none(), "{bad:?}");
    }
}

// ── a tunnel still starting (review round 1) ─────────────────────────────────

#[tokio::test]
async fn a_port_that_accepts_without_the_plugin_saying_it_opened_it_is_not_this_tunnel() {
    // `silent` listens but never prints "Port N opened": as if another process
    // had taken the port between the daemon's check and the plugin's bind.
    let fx = Fx::new("silent");
    assert_eq!(
        fx.open("staging-portal-read").await,
        Err(TunnelRefusal::TunnelFailed)
    );
    assert!(fx.broker.list().is_empty());
    assert!(fx.audit.of("env_tunnel_opened").is_empty());
    assert_eq!(fx.signals.names().first(), Some(&libc::SIGTERM));
}

#[tokio::test]
async fn a_reload_that_removes_a_tunnel_while_it_starts_stops_it_instead_of_opening_it() {
    let fx = Fx::new("slow");
    let h = fx.begin("staging-portal-read");
    wait_until("the CLI to start", || !fx.invocations().is_empty()).await;

    fx.write_spec(&Spec {
        omit: vec!["staging-portal-read"],
        ..Spec::default()
    });
    let preview = fx.broker.preview(PeerTrust::OperatorApp, "c1").unwrap();
    let pid = j(&preview)["preview_id"].as_str().unwrap().to_owned();
    fx.broker
        .confirm_reload(PeerTrust::OperatorApp, "c1", &pid)
        .await
        .unwrap();

    assert_eq!(h.await.unwrap(), Err(TunnelRefusal::UnknownTunnel));
    assert!(
        fx.broker.list().is_empty(),
        "nothing runs under the old entry"
    );
    assert!(fx.audit.of("env_tunnel_opened").is_empty());
    assert_eq!(fx.signals.names().first(), Some(&libc::SIGTERM));
    // The slot is free again (only the removed entry is gone).
    let other = fx.open_ok("staging-reports-read").await;
    assert!(listening(other.port));
    fx.broker.shutdown().await;
}

#[tokio::test]
async fn an_aws_config_swapped_while_the_cli_starts_refuses_the_tunnel_and_stops_it() {
    let fx = Fx::new("slow");
    let h = fx.begin("staging-portal-read");
    wait_until("the CLI to start", || !fx.invocations().is_empty()).await;

    // Another same-user process points the profile at another account.
    let config = fx.state_dir.join("aws-config");
    std::fs::write(
        &config,
        "[profile nostromo-staging-portal-read]\nsso_account_id = 000000000001\n\
         sso_role_name = example-other\n",
    )
    .unwrap();
    chmod(&config, 0o600);

    assert_eq!(h.await.unwrap(), Err(TunnelRefusal::TunnelFailed));
    assert!(fx.broker.list().is_empty());
    assert!(fx.audit.of("env_tunnel_opened").is_empty());
    assert_eq!(fx.signals.names().first(), Some(&libc::SIGTERM));
    assert_eq!(fx.audit.refusal_codes(), ["tunnel_failed"]);
}

#[tokio::test]
async fn shutdown_while_a_tunnel_starts_stops_it_and_refuses_anything_new() {
    let fx = Fx::new("slow");
    let h = fx.begin("staging-portal-read");
    wait_until("the CLI to start", || !fx.invocations().is_empty()).await;

    fx.broker.shutdown().await;

    assert_eq!(h.await.unwrap(), Err(TunnelRefusal::TunnelFailed));
    assert!(fx.broker.list().is_empty());
    assert!(fx.audit.of("env_tunnel_opened").is_empty());
    assert_eq!(fx.signals.names().first(), Some(&libc::SIGTERM));
    assert!(
        !fx.state_dir.join(LEDGER_FILE).exists(),
        "nothing is left running, so the ledger is gone"
    );
    assert_eq!(
        fx.open("staging-reports-read").await,
        Err(TunnelRefusal::TunnelFailed),
        "a stopping daemon opens nothing"
    );
}
