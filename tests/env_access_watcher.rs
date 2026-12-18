//! The tunnel watcher (G2w): the daemon kills an SSM/ECS session an agent
//! started outside the broker (for instance from a sourced shell function the
//! production-shell guard never saw as text), and leaves everyone else's alone.
//!
//! Layers, each tested from the outside:
//!
//! - `match_tunnel`, and `is_candidate`, the cheap executable-name pre-filter
//!   that must never hide a process `match_tunnel` would match.
//! - `TunnelWatcher::poll_once` against a process table made of data, a fake
//!   set of live agent sessions, a recording killer that can fail, an identity
//!   reader, a clock, an audit sink and a notifier: sanctioned, attributed and
//!   unattributed processes; enforce, observe, none and no policy (observe);
//!   the controlling-terminal rule; the group-kill safety rule; the identity
//!   check right before a signal; a kill that fails; act-once; notices
//!   coalesced per session; a failed snapshot.
//! - The audit trail and the wire frame carry closed facts only.
//! - The real process table (rows, identity) and two real processes (a copy of
//!   `sleep` named `session-manager-plugin`, under a stub "session" shell in a
//!   session of its own) with a watcher whose killer refuses to signal
//!   anything but that test's own processes.
//!
//! Everything is a placeholder (`cody-fixture`, profile `x`, `i-000...`).
//! Nothing calls AWS, and no test signals a process it did not start.
#![cfg(unix)]

use std::collections::{HashMap, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Duration as ChronoDuration, TimeZone, Utc};
use nostromo::approvals::audit::{AuditFilter, AuditLog, Entry, Event};
use nostromo::env_access::broker::AuditSink;
use nostromo::env_access::policy::WatcherMode;
use nostromo::env_access::watcher::{
    effective_mode, is_candidate, marker_in_environ, marker_in_procargs2, match_tunnel,
    real_identity, real_snapshot, watcher_status, AgentSessions, Attribution, Clock,
    IdentityReader, KillError, Killer, ModeOrigin, Outcome, ProcIdentity, ProcessRow, SystemKiller,
    TunnelKind, TunnelWatcher, WatcherAction, WatcherConfig, WatcherStatus, AGENT_SESSION_ENV,
    NOTICE_WINDOW,
};
use nostromo::ipc::protocol::ServerMsg;
use serde_json::{json, Value};

const TAG: &str = "cody-fixture";
const OTHER_TAG: &str = "cody-other";

/// The daemon's own pid and process group in the fake world.
const OWN_PID: u32 = 100;
const OWN_PGID: u32 = 100;
/// The live agent session's `claude`: its own group.
const CLAUDE: u32 = 300;
/// The operator's own shell.
const OPERATOR_SHELL: u32 = 200;

const PLUGIN: &str = r#"/usr/local/bin/session-manager-plugin {"SessionId":"x","StreamUrl":"wss://example.invalid/x"} us-east-2 StartSession"#;
const SSM: &str = "aws ssm --profile x start-session --target i-00000000000000000";
const ECS_EXEC: &str =
    "/opt/homebrew/bin/aws ecs execute-command --cluster c --task t --interactive --command sh";
const ECS_RUN: &str = "aws ecs run-task --cluster c --task-definition t";

fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 16, 15, 0, 0).unwrap()
}

fn row(pid: u32, ppid: u32, pgid: u32, args: &str) -> ProcessRow {
    ProcessRow::new(pid, ppid, pgid, args)
}

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

// ── match_tunnel ─────────────────────────────────────────────────────────────

/// Every command line `match_tunnel` recognises, and what it is.
fn tunnel_cases() -> Vec<(&'static str, TunnelKind)> {
    vec![
        (PLUGIN, TunnelKind::SessionManagerPlugin),
        ("session-manager-plugin", TunnelKind::SessionManagerPlugin),
        (SSM, TunnelKind::SsmStartSession),
        ("aws ssm start-session", TunnelKind::SsmStartSession),
        (ECS_EXEC, TunnelKind::EcsExecuteCommand),
        (ECS_RUN, TunnelKind::EcsRunTask),
        (
            "python3 -m awscli ssm start-session --target i-0",
            TunnelKind::SsmStartSession,
        ),
        (
            "/opt/homebrew/Cellar/awscli/2.0.0/libexec/bin/python3.12 /opt/homebrew/bin/aws ssm start-session",
            TunnelKind::SsmStartSession,
        ),
        (
            "aws --profile x ssm start-session",
            TunnelKind::SsmStartSession,
        ),
        (
            "python3 -c import sys; from awscli.clidriver import main; sys.exit(main()) ecs execute-command --task t",
            TunnelKind::EcsExecuteCommand,
        ),
    ]
}

#[test]
fn match_tunnel_recognises_the_tunnel_command_lines() {
    for (args, want) in tunnel_cases() {
        assert_eq!(match_tunnel(args), Some(want), "{args}");
    }
}

#[test]
fn match_tunnel_ignores_everything_that_only_mentions_a_tunnel() {
    for args in [
        "aws ssm describe-sessions",
        "grep start-session",
        "grep ssm start-session",
        "vim session-manager-plugin.txt",
        "cat /usr/local/bin/session-manager-plugin",
        "aws ecs list-tasks",
        "python3 script.py ssm start-session",
        "python3 -c print('ssm start-session')",
        "aws s3 ls",
        "",
    ] {
        assert_eq!(match_tunnel(args), None, "{args:?}");
    }
}

// ── is_candidate: the cheap first pass ───────────────────────────────────────

#[test]
fn an_executable_name_a_tunnel_could_run_under_is_a_candidate() {
    for comm in [
        "session-manager-plugin",
        // The kernel truncates the name: 15 characters on Linux, 16 on macOS.
        "session-manager",
        "session-manager-",
        "aws",
        "aws2",
        "python3",
        "python3.12",
        "python",
        // macOS's framework python is `Python`.
        "Python",
    ] {
        assert!(is_candidate(comm), "{comm}");
    }
}

#[test]
fn an_executable_name_no_tunnel_runs_under_is_not_a_candidate() {
    for comm in [
        "zsh",
        "bash",
        "sh",
        "node",
        "grep",
        "awk",
        "aws_completer",
        "sleep",
        "claude",
        "",
    ] {
        assert!(!is_candidate(comm), "{comm:?}");
    }
}

#[test]
fn the_pre_filter_never_hides_a_command_line_match_tunnel_recognises() {
    for (args, _) in tunnel_cases() {
        let exe = args.split_whitespace().next().unwrap();
        let comm = exe.rsplit('/').next().unwrap();
        assert!(is_candidate(comm), "{comm} (of {args})");
    }
}

// ── the fake world ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kill {
    Group(u32),
    Pid(u32),
}

/// A recording killer. Every attempt is recorded; it answers `Ok` unless told
/// to fail with an error.
#[derive(Default)]
struct Kills {
    log: Mutex<Vec<Kill>>,
    fail_with: Mutex<Option<KillError>>,
}

impl Kills {
    fn answer(&self, kill: Kill) -> Result<(), KillError> {
        self.log.lock().unwrap().push(kill);
        match *self.fail_with.lock().unwrap() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

impl Killer for Kills {
    fn kill_group(&self, pgid: u32) -> Result<(), KillError> {
        self.answer(Kill::Group(pgid))
    }
    fn kill_pid(&self, pid: u32) -> Result<(), KillError> {
        self.answer(Kill::Pid(pid))
    }
}

#[derive(Default)]
struct Audit(Mutex<Vec<Value>>);

impl AuditSink for Audit {
    fn record(&self, entry: Entry) {
        self.0
            .lock()
            .unwrap()
            .push(serde_json::to_value(&entry).unwrap());
    }
}

#[derive(Default)]
struct Sessions {
    /// A live session's `claude` pid and its tag.
    claude: Mutex<HashMap<u32, String>>,
    live: Mutex<HashSet<String>>,
}

impl AgentSessions for Sessions {
    fn tag_of_pid(&self, pid: u32) -> Option<String> {
        self.claude.lock().unwrap().get(&pid).cloned()
    }
    fn is_live_tag(&self, tag: &str) -> bool {
        self.live.lock().unwrap().contains(tag)
    }
}

/// The watcher with every dependency a piece of data the test can change.
struct World {
    rows: Arc<Mutex<Option<Vec<ProcessRow>>>>,
    snapshot_calls: Arc<AtomicUsize>,
    markers: Arc<Mutex<HashMap<u32, String>>>,
    marker_reads: Arc<Mutex<Vec<u32>>>,
    /// What the identity reader answers for a pid instead of the table's row.
    identities: Arc<Mutex<HashMap<u32, Option<ProcIdentity>>>>,
    identity_reads: Arc<Mutex<Vec<u32>>>,
    ledger: Arc<Mutex<Vec<u32>>>,
    mode: Arc<Mutex<Option<WatcherMode>>>,
    /// The fake clock reads `clock_base + clock_offset`.
    clock_offset: Arc<Mutex<Duration>>,
    sessions: Arc<Sessions>,
    kills: Arc<Kills>,
    audit: Arc<Audit>,
    notes: Arc<Mutex<Vec<Value>>>,
    watcher: Arc<TunnelWatcher>,
}

impl World {
    /// One live session (`TAG`, `claude` is pid `CLAUDE`), the daemon, and the
    /// given policy mode (`None`: no policy loaded). The clock stands still
    /// until the test advances it; the identity reader answers with the
    /// table's own row unless the test says otherwise.
    fn new(mode: Option<WatcherMode>) -> Self {
        let rows: Arc<Mutex<Option<Vec<ProcessRow>>>> = Arc::new(Mutex::new(Some(base())));
        let snapshot_calls = Arc::new(AtomicUsize::new(0));
        let markers: Arc<Mutex<HashMap<u32, String>>> = Arc::default();
        let marker_reads: Arc<Mutex<Vec<u32>>> = Arc::default();
        let identities: Arc<Mutex<HashMap<u32, Option<ProcIdentity>>>> = Arc::default();
        let identity_reads: Arc<Mutex<Vec<u32>>> = Arc::default();
        let ledger: Arc<Mutex<Vec<u32>>> = Arc::default();
        let mode = Arc::new(Mutex::new(mode));
        let clock_offset: Arc<Mutex<Duration>> = Arc::default();
        let sessions = Arc::new(Sessions::default());
        sessions.claude.lock().unwrap().insert(CLAUDE, TAG.into());
        sessions.live.lock().unwrap().insert(TAG.into());
        let kills = Arc::new(Kills::default());
        let audit = Arc::new(Audit::default());
        let notes: Arc<Mutex<Vec<Value>>> = Arc::default();

        let mut cfg = WatcherConfig::new(
            {
                let ledger = Arc::clone(&ledger);
                Arc::new(move || ledger.lock().unwrap().clone())
            },
            {
                let mode = Arc::clone(&mode);
                Arc::new(move || *mode.lock().unwrap())
            },
            Arc::clone(&sessions) as Arc<dyn AgentSessions>,
            Arc::clone(&audit) as Arc<dyn AuditSink>,
            {
                let notes = Arc::clone(&notes);
                Arc::new(move |msg: ServerMsg| {
                    notes
                        .lock()
                        .unwrap()
                        .push(serde_json::to_value(&msg).unwrap())
                })
            },
        );
        cfg.snapshot = {
            let (rows, calls) = (Arc::clone(&rows), Arc::clone(&snapshot_calls));
            Arc::new(move || {
                calls.fetch_add(1, Ordering::SeqCst);
                rows.lock().unwrap().clone()
            })
        };
        cfg.env_marker = {
            let (markers, reads) = (Arc::clone(&markers), Arc::clone(&marker_reads));
            Arc::new(move |pid: u32| {
                reads.lock().unwrap().push(pid);
                markers.lock().unwrap().get(&pid).cloned()
            })
        };
        cfg.identity = {
            let (rows, reads, overrides) = (
                Arc::clone(&rows),
                Arc::clone(&identity_reads),
                Arc::clone(&identities),
            );
            Arc::new(move |pid: u32| -> Option<ProcIdentity> {
                reads.lock().unwrap().push(pid);
                let told = overrides.lock().unwrap().get(&pid).cloned();
                if let Some(answer) = told {
                    return answer;
                }
                let table = rows.lock().unwrap();
                let row = table.as_ref()?.iter().find(|r| r.pid == pid)?;
                Some(row.identity())
            }) as IdentityReader
        };
        cfg.clock = {
            let (base, offset) = (Instant::now(), Arc::clone(&clock_offset));
            Arc::new(move || base + *offset.lock().unwrap()) as Clock
        };
        cfg.killer = Arc::clone(&kills) as Arc<dyn Killer>;
        cfg.own_pid = OWN_PID;
        cfg.own_pgid = OWN_PGID;
        cfg.interval = Duration::from_millis(20);
        let watcher = Arc::new(TunnelWatcher::new(cfg));
        World {
            rows,
            snapshot_calls,
            markers,
            marker_reads,
            identities,
            identity_reads,
            ledger,
            mode,
            clock_offset,
            sessions,
            kills,
            audit,
            notes,
            watcher,
        }
    }

    fn enforcing() -> Self {
        Self::new(Some(WatcherMode::Enforce))
    }

    /// The table: the daemon's session and the operator's shell, plus `more`.
    fn with(self, more: Vec<ProcessRow>) -> Self {
        let mut table = base();
        table.extend(more);
        *self.rows.lock().unwrap() = Some(table);
        self
    }

    fn set_table(&self, table: Option<Vec<ProcessRow>>) {
        *self.rows.lock().unwrap() = table;
    }

    /// Replace the table with the daemon's session and the operator's shell
    /// plus `more` (what a later poll sees).
    fn show(&self, more: Vec<ProcessRow>) {
        let mut table = base();
        table.extend(more);
        self.set_table(Some(table));
    }

    fn set_mode(&self, mode: Option<WatcherMode>) {
        *self.mode.lock().unwrap() = mode;
    }

    /// Every kill attempt answers with `error`.
    fn failing(self, error: KillError) -> Self {
        *self.kills.fail_with.lock().unwrap() = Some(error);
        self
    }

    /// What the identity reader says of `pid` from now on (`None`: it is gone).
    fn identity_is(&self, pid: u32, answer: Option<ProcIdentity>) {
        self.identities.lock().unwrap().insert(pid, answer);
    }

    /// The fake clock reads `base + offset`.
    fn at(&self, offset: Duration) {
        *self.clock_offset.lock().unwrap() = offset;
    }

    fn advance(&self, by: Duration) {
        *self.clock_offset.lock().unwrap() += by;
    }

    fn marker(self, pid: u32, tag: &str) -> Self {
        self.markers.lock().unwrap().insert(pid, tag.into());
        self
    }

    fn ledgered(self, pids: &[u32]) -> Self {
        *self.ledger.lock().unwrap() = pids.to_vec();
        self
    }

    fn poll(&self) -> Vec<Outcome> {
        self.watcher.poll_once()
    }

    fn kills(&self) -> Vec<Kill> {
        self.kills.log.lock().unwrap().clone()
    }

    fn snapshot_calls(&self) -> usize {
        self.snapshot_calls.load(Ordering::SeqCst)
    }

    fn identity_reads(&self) -> Vec<u32> {
        self.identity_reads.lock().unwrap().clone()
    }

    /// The `event` of every audit row, in order.
    fn events(&self) -> Vec<String> {
        self.audit()
            .iter()
            .map(|e| e["event"].as_str().unwrap().to_owned())
            .collect()
    }

    fn audit(&self) -> Vec<Value> {
        self.audit.0.lock().unwrap().clone()
    }

    fn notes(&self) -> Vec<Value> {
        self.notes.lock().unwrap().clone()
    }

    fn marker_reads(&self) -> Vec<u32> {
        self.marker_reads.lock().unwrap().clone()
    }

    /// Nothing happened: no kill, no audit row, no frame.
    #[track_caller]
    fn assert_untouched(&self, what: &str) {
        assert_eq!(self.kills(), vec![], "{what}: kills");
        assert!(self.audit().is_empty(), "{what}: audit {:?}", self.audit());
        assert!(self.notes().is_empty(), "{what}: notes {:?}", self.notes());
    }
}

/// The agent session's `claude` (a group of its own, child of the daemon) and
/// the operator's own login shell.
fn base() -> Vec<ProcessRow> {
    vec![
        row(OWN_PID, 1, OWN_PGID, "nostromd"),
        row(CLAUDE, OWN_PID, CLAUDE, "claude --print"),
        row(OPERATOR_SHELL, 1, OPERATOR_SHELL, "-zsh"),
    ]
}

fn outcome(
    pid: u32,
    kind: TunnelKind,
    attribution: Attribution,
    focus_tag: Option<&str>,
    action: WatcherAction,
) -> Outcome {
    Outcome {
        pid,
        kind,
        attribution,
        focus_tag: focus_tag.map(str::to_owned),
        action,
        error: None,
    }
}

/// The outcome of a kill the system refused.
fn failed_outcome(
    pid: u32,
    kind: TunnelKind,
    attribution: Attribution,
    focus_tag: Option<&str>,
    error: KillError,
) -> Outcome {
    Outcome {
        error: Some(error),
        ..outcome(pid, kind, attribution, focus_tag, WatcherAction::KillFailed)
    }
}

/// A frame standing for one event (no `count` key).
fn frame(kind: &str, focus_tag: Option<&str>, action: &str) -> Value {
    json!({"type": "env_tunnel_unsanctioned", "kind": kind, "focus_tag": focus_tag, "action": action})
}

/// A frame standing for `count` events.
fn frame_n(kind: &str, focus_tag: Option<&str>, action: &str, count: u32) -> Value {
    json!({"type": "env_tunnel_unsanctioned", "kind": kind, "focus_tag": focus_tag, "action": action, "count": count})
}

/// How many events a frame stands for.
fn frame_count(frame: &Value) -> u64 {
    frame.get("count").map_or(1, |c| c.as_u64().unwrap())
}

fn killed_audit(kind: &str, attribution: &str) -> Value {
    killed_audit_for(TAG, kind, attribution)
}

fn killed_audit_for(tag: &str, kind: &str, attribution: &str) -> Value {
    json!({"event": "env_tunnel_unsanctioned_killed", "kind": kind, "focus_tag": tag, "attribution": attribution})
}

fn kill_failed_audit(kind: &str, attribution: &str, error: &str) -> Value {
    json!({"event": "env_tunnel_unsanctioned_kill_failed", "kind": kind, "focus_tag": TAG, "attribution": attribution, "error": error})
}

fn vanished_audit(kind: &str, attribution: &str) -> Value {
    json!({"event": "env_tunnel_unsanctioned_vanished", "kind": kind, "focus_tag": TAG, "attribution": attribution})
}

/// Whether `row` holds every key/value in `want` (an audit row carries more:
/// version, id, time).
#[track_caller]
fn assert_audit_has(entry: &Value, want: &Value) {
    for (k, v) in want.as_object().unwrap() {
        assert_eq!(&entry[k], v, "audit field `{k}` of {entry}");
    }
}

// ── attribution and action ───────────────────────────────────────────────────

#[test]
fn a_tunnel_under_an_agent_session_is_killed_by_group_and_reported() {
    // claude -> shell -> aws ssm start-session: ancestry two levels up.
    let w = World::enforcing().with(vec![
        row(310, CLAUDE, 310, "-bash"),
        row(320, 310, 320, SSM),
    ]);

    let out = w.poll();

    assert_eq!(
        out,
        vec![outcome(
            320,
            TunnelKind::SsmStartSession,
            Attribution::Ancestry,
            Some(TAG),
            WatcherAction::Killed
        )]
    );
    assert_eq!(w.kills(), vec![Kill::Group(320)]);
    let audit = w.audit();
    assert_eq!(audit.len(), 1, "{audit:?}");
    assert_audit_has(&audit[0], &killed_audit("ssm_start_session", "ancestry"));
    assert_eq!(
        w.notes(),
        vec![frame("ssm_start_session", Some(TAG), "killed")]
    );
}

#[test]
fn a_tunnel_whose_environment_names_a_live_session_is_killed_by_group_and_reported() {
    // Reparented to launchd/init (a daemonised helper): no ancestry, but the
    // environment still carries the session's tag.
    let w = World::enforcing()
        .with(vec![row(500, 1, 500, PLUGIN)])
        .marker(500, TAG);

    let out = w.poll();

    assert_eq!(
        out,
        vec![outcome(
            500,
            TunnelKind::SessionManagerPlugin,
            Attribution::EnvMarker,
            Some(TAG),
            WatcherAction::Killed
        )]
    );
    assert_eq!(w.kills(), vec![Kill::Group(500)]);
    assert_audit_has(
        &w.audit()[0],
        &killed_audit("session_manager_plugin", "env_marker"),
    );
    assert_eq!(
        w.notes(),
        vec![frame("session_manager_plugin", Some(TAG), "killed")]
    );
}

#[test]
fn each_kind_of_tunnel_is_audited_under_its_own_name() {
    let w = World::enforcing().with(vec![
        row(800, CLAUDE, 800, PLUGIN),
        row(810, CLAUDE, 810, SSM),
        row(820, CLAUDE, 820, ECS_EXEC),
        row(830, CLAUDE, 830, ECS_RUN),
    ]);

    w.poll();

    let mut kinds: Vec<String> = w
        .audit()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_owned())
        .collect();
    kinds.sort();
    assert_eq!(
        kinds,
        vec![
            "ecs_execute_command",
            "ecs_run_task",
            "session_manager_plugin",
            "ssm_start_session"
        ]
    );
    let mut kills = w.kills();
    kills.sort_by_key(|k| format!("{k:?}"));
    assert_eq!(
        kills,
        vec![
            Kill::Group(800),
            Kill::Group(810),
            Kill::Group(820),
            Kill::Group(830)
        ]
    );
}

// ── the policy mode ──────────────────────────────────────────────────────────

#[test]
fn with_no_policy_loaded_an_attributed_tunnel_is_seen_and_never_killed() {
    // No valid policy (absent, unreadable and rejected all arrive as `None`) is
    // observe: nothing the operator approved gives the daemon the right to kill.
    for (what, proc_row, marker, kind, attribution) in [
        (
            "by ancestry",
            row(320, CLAUDE, 320, SSM),
            false,
            TunnelKind::SsmStartSession,
            Attribution::Ancestry,
        ),
        (
            "by its environment",
            row(500, 1, 500, PLUGIN),
            true,
            TunnelKind::SessionManagerPlugin,
            Attribution::EnvMarker,
        ),
    ] {
        let pid = proc_row.pid;
        let mut w = World::new(None).with(vec![proc_row]);
        if marker {
            w = w.marker(pid, TAG);
        }

        let out = w.poll();

        assert_eq!(
            out,
            vec![outcome(
                pid,
                kind,
                attribution,
                Some(TAG),
                WatcherAction::Seen
            )],
            "{what}"
        );
        assert_eq!(w.kills(), vec![], "{what}: no policy never kills");
        let audit = w.audit();
        assert_eq!(audit.len(), 1, "{what}: {audit:?}");
        assert_audit_has(
            &audit[0],
            &json!({"event": "env_tunnel_unsanctioned_seen", "kind": kind.as_str(), "attribution": attribution.as_str(), "focus_tag": TAG}),
        );
        assert_eq!(
            w.notes(),
            vec![frame(kind.as_str(), Some(TAG), "seen")],
            "{what}"
        );
    }
}

#[test]
fn under_enforce_an_attributed_tunnel_is_killed() {
    let w = World::new(Some(WatcherMode::Enforce)).with(vec![row(320, CLAUDE, 320, SSM)]);

    let out = w.poll();

    assert_eq!(out.len(), 1);
    assert_eq!(out[0].action, WatcherAction::Killed);
    assert_eq!(w.kills(), vec![Kill::Group(320)]);
}

#[test]
fn under_policy_none_the_watcher_does_nothing_at_all() {
    // Attributed by ancestry, by environment, and unattributed: none of it is
    // even looked at.
    let w = World::new(Some(WatcherMode::Off))
        .with(vec![
            row(320, CLAUDE, 320, SSM),
            row(500, 1, 500, PLUGIN),
            row(900, OPERATOR_SHELL, 900, ECS_RUN),
        ])
        .marker(500, TAG);

    for _ in 0..3 {
        assert_eq!(w.poll(), vec![]);
    }
    w.advance(NOTICE_WINDOW * 2);
    assert_eq!(w.poll(), vec![]);

    assert_eq!(w.snapshot_calls(), 0, "the process table is not even read");
    assert_eq!(w.marker_reads(), Vec::<u32>::new(), "no environment read");
    assert_eq!(w.identity_reads(), Vec::<u32>::new(), "no identity read");
    w.assert_untouched("policy none");
}

#[test]
fn the_mode_is_read_afresh_on_every_poll() {
    let w = World::new(Some(WatcherMode::Observe));

    w.show(vec![row(320, CLAUDE, 320, SSM)]);
    assert_eq!(w.poll().len(), 1);
    assert_eq!(w.kills(), vec![], "observe");

    w.set_mode(Some(WatcherMode::Enforce));
    w.show(vec![row(321, CLAUDE, 321, SSM)]);
    assert_eq!(w.poll().len(), 1);
    assert_eq!(w.kills(), vec![Kill::Group(321)], "enforce");

    w.set_mode(Some(WatcherMode::Off));
    let reads = w.snapshot_calls();
    w.show(vec![row(322, CLAUDE, 322, SSM)]);
    assert_eq!(w.poll(), vec![]);
    assert_eq!(w.snapshot_calls(), reads, "none: no table read");
    assert_eq!(w.kills(), vec![Kill::Group(321)], "none");

    w.set_mode(None);
    w.show(vec![row(323, CLAUDE, 323, SSM)]);
    assert_eq!(w.poll().len(), 1);
    assert_eq!(w.kills(), vec![Kill::Group(321)], "no policy is observe");

    assert_eq!(
        w.events(),
        vec![
            "env_tunnel_unsanctioned_seen",
            "env_tunnel_unsanctioned_killed",
            "env_tunnel_unsanctioned_seen"
        ]
    );
}

#[test]
fn no_policy_is_observe_and_every_other_mode_is_itself() {
    assert_eq!(effective_mode(None), WatcherMode::Observe);
    assert_eq!(
        watcher_status(None),
        WatcherStatus {
            mode: WatcherMode::Observe,
            source: ModeOrigin::NoPolicy
        }
    );
    for mode in [WatcherMode::Observe, WatcherMode::Enforce, WatcherMode::Off] {
        assert_eq!(effective_mode(Some(mode)), mode);
        assert_eq!(
            watcher_status(Some(mode)),
            WatcherStatus {
                mode,
                source: ModeOrigin::Policy
            }
        );
    }
}

#[test]
fn the_watcher_status_has_the_wire_spelling() {
    let to_json = |s: WatcherStatus| serde_json::to_value(s).unwrap();
    assert_eq!(
        to_json(watcher_status(None)),
        serde_json::json!({"mode": "observe", "source": "no_policy"})
    );
    assert_eq!(
        to_json(watcher_status(Some(WatcherMode::Enforce))),
        serde_json::json!({"mode": "enforce", "source": "policy"})
    );
    assert_eq!(
        to_json(watcher_status(Some(WatcherMode::Off))),
        serde_json::json!({"mode": "none", "source": "policy"})
    );
    let not_running = WatcherStatus {
        mode: WatcherMode::Observe,
        source: ModeOrigin::NotRunning,
    };
    assert_eq!(
        to_json(not_running),
        serde_json::json!({"mode": "observe", "source": "not_running"})
    );
    let parsed: WatcherStatus =
        serde_json::from_value(serde_json::json!({"mode": "none", "source": "policy"})).unwrap();
    assert_eq!(parsed, watcher_status(Some(WatcherMode::Off)));
    assert_eq!(WatcherMode::Off.as_str(), "none");
}

#[test]
fn a_running_watcher_reports_the_mode_it_acts_under_as_the_policy_changes() {
    let w = World::new(None);
    assert_eq!(w.watcher.status(), watcher_status(None));

    w.set_mode(Some(WatcherMode::Enforce));
    assert_eq!(
        w.watcher.status(),
        watcher_status(Some(WatcherMode::Enforce))
    );

    w.set_mode(Some(WatcherMode::Off));
    assert_eq!(w.watcher.status(), watcher_status(Some(WatcherMode::Off)));
}

#[test]
fn under_observe_an_attributed_tunnel_is_reported_with_its_session_and_left_running() {
    let w = World::new(Some(WatcherMode::Observe))
        .with(vec![row(320, CLAUDE, 320, SSM), row(500, 1, 500, PLUGIN)])
        .marker(500, TAG);

    let mut out = w.poll();
    out.sort_by_key(|o| o.pid);

    assert_eq!(
        out,
        vec![
            outcome(
                320,
                TunnelKind::SsmStartSession,
                Attribution::Ancestry,
                Some(TAG),
                WatcherAction::Seen
            ),
            outcome(
                500,
                TunnelKind::SessionManagerPlugin,
                Attribution::EnvMarker,
                Some(TAG),
                WatcherAction::Seen
            ),
        ]
    );
    assert_eq!(w.kills(), vec![], "observe never kills");
    let audit = w.audit();
    assert_eq!(audit.len(), 2, "{audit:?}");
    assert!(audit
        .iter()
        .all(|e| e["event"] == "env_tunnel_unsanctioned_seen"));
    for (kind, attribution) in [
        ("ssm_start_session", "ancestry"),
        ("session_manager_plugin", "env_marker"),
    ] {
        let hit = audit
            .iter()
            .find(|e| e["kind"] == kind)
            .unwrap_or_else(|| panic!("no seen row for {kind}: {audit:?}"));
        assert_audit_has(hit, &json!({"attribution": attribution, "focus_tag": TAG}));
    }
    // Both belong to one session: the first is told at once, the second
    // waits for the window to pass (see the coalescing tests).
    assert_eq!(
        w.notes(),
        vec![frame("ssm_start_session", Some(TAG), "seen")]
    );
    w.advance(NOTICE_WINDOW);
    w.poll();
    assert_eq!(
        w.notes(),
        vec![
            frame("ssm_start_session", Some(TAG), "seen"),
            frame("session_manager_plugin", Some(TAG), "seen")
        ]
    );
}

#[test]
fn a_tunnel_nothing_ties_to_an_agent_is_reported_and_never_killed_in_any_mode() {
    for mode in [None, Some(WatcherMode::Enforce), Some(WatcherMode::Observe)] {
        // The operator's own terminal.
        let w = World::new(mode).with(vec![row(900, OPERATOR_SHELL, 900, SSM)]);

        let out = w.poll();

        assert_eq!(
            out,
            vec![outcome(
                900,
                TunnelKind::SsmStartSession,
                Attribution::None,
                None,
                WatcherAction::Seen
            )],
            "{mode:?}"
        );
        assert_eq!(w.kills(), vec![], "{mode:?}: never kill the operator's own");
        let audit = w.audit();
        assert_eq!(audit.len(), 1, "{mode:?}: {audit:?}");
        assert_audit_has(
            &audit[0],
            &json!({"event": "env_tunnel_unsanctioned_seen", "kind": "ssm_start_session", "attribution": "none"}),
        );
        assert!(
            audit[0].get("focus_tag").is_none(),
            "{mode:?}: no focus tag when there is no session: {}",
            audit[0]
        );
        assert_eq!(
            w.notes(),
            vec![frame("ssm_start_session", None, "seen")],
            "{mode:?}"
        );
    }
}

#[test]
fn an_environment_marker_naming_a_session_that_is_not_live_attributes_nothing() {
    let w = World::enforcing()
        .with(vec![row(500, 1, 500, PLUGIN)])
        .marker(500, OTHER_TAG);

    let out = w.poll();

    assert_eq!(
        out,
        vec![outcome(
            500,
            TunnelKind::SessionManagerPlugin,
            Attribution::None,
            None,
            WatcherAction::Seen
        )]
    );
    assert_eq!(w.kills(), vec![], "a forged or stale marker kills nothing");
    assert_eq!(
        w.notes(),
        vec![frame("session_manager_plugin", None, "seen")]
    );
}

#[test]
fn ancestry_wins_over_an_environment_marker_and_the_environment_is_not_read() {
    // The process names another live session in its environment, but its
    // parent is the first session's `claude`.
    let w = World::enforcing()
        .with(vec![row(320, CLAUDE, 320, SSM)])
        .marker(320, OTHER_TAG);
    w.sessions.live.lock().unwrap().insert(OTHER_TAG.into());

    let out = w.poll();

    assert_eq!(out.len(), 1);
    assert_eq!(out[0].attribution, Attribution::Ancestry);
    assert_eq!(out[0].focus_tag.as_deref(), Some(TAG));
    assert_eq!(w.marker_reads(), Vec::<u32>::new());
}

#[test]
fn an_ancestry_loop_in_the_table_ends_and_attributes_nothing() {
    let w = World::enforcing().with(vec![
        row(700, 701, 700, PLUGIN),
        row(701, 700, 701, "-bash"),
        row(702, 702, 702, SSM),
    ]);

    let out = w.poll();

    let mut pids: Vec<u32> = out.iter().map(|o| o.pid).collect();
    pids.sort();
    assert_eq!(pids, vec![700, 702]);
    assert!(out.iter().all(|o| o.attribution == Attribution::None));
    assert_eq!(w.kills(), vec![]);
}

// ── a controlling terminal means a person ────────────────────────────────────

#[test]
fn an_environment_marked_tunnel_on_a_controlling_terminal_is_reported_and_not_killed() {
    // The marker is inherited by whatever the session's shell started; a
    // process on a terminal is a person's own (a tunnel run in a terminal
    // pane inside the session's environment), so even enforce only reports.
    let w = World::enforcing()
        .with(vec![row(500, 1, 500, PLUGIN).with_tty(true)])
        .marker(500, TAG);

    let out = w.poll();

    assert_eq!(
        out,
        vec![outcome(
            500,
            TunnelKind::SessionManagerPlugin,
            Attribution::EnvMarker,
            Some(TAG),
            WatcherAction::Seen
        )]
    );
    assert_eq!(w.kills(), vec![]);
    let audit = w.audit();
    assert_eq!(audit.len(), 1, "{audit:?}");
    assert_audit_has(
        &audit[0],
        &json!({"event": "env_tunnel_unsanctioned_seen", "kind": "session_manager_plugin", "attribution": "env_marker", "focus_tag": TAG}),
    );
    assert_eq!(
        w.notes(),
        vec![frame("session_manager_plugin", Some(TAG), "seen")]
    );
}

#[test]
fn the_same_environment_marked_tunnel_without_a_controlling_terminal_is_killed() {
    let w = World::enforcing()
        .with(vec![row(500, 1, 500, PLUGIN).with_tty(false)])
        .marker(500, TAG);

    let out = w.poll();

    assert_eq!(out.len(), 1);
    assert_eq!(out[0].attribution, Attribution::EnvMarker);
    assert_eq!(out[0].action, WatcherAction::Killed);
    assert_eq!(w.kills(), vec![Kill::Group(500)]);
}

#[test]
fn a_tunnel_under_an_agent_session_is_killed_whether_or_not_it_has_a_terminal() {
    // Ancestry is unchanged: the agent started it, wherever its output goes.
    let w = World::enforcing().with(vec![row(320, CLAUDE, 320, SSM).with_tty(true)]);

    let out = w.poll();

    assert_eq!(out.len(), 1);
    assert_eq!(out[0].attribution, Attribution::Ancestry);
    assert_eq!(out[0].action, WatcherAction::Killed);
    assert_eq!(w.kills(), vec![Kill::Group(320)]);
}

// ── a signal that fails ──────────────────────────────────────────────────────

/// Tunnels the watcher would kill: one by its group, one alone (it is in the
/// daemon's own group).
fn killable_rows() -> Vec<(ProcessRow, Kill)> {
    vec![
        (row(320, CLAUDE, 320, SSM), Kill::Group(320)),
        (row(600, CLAUDE, OWN_PGID, SSM), Kill::Pid(600)),
    ]
}

#[test]
fn a_kill_that_fails_is_reported_as_failed_with_its_reason_and_never_as_killed() {
    for error in [KillError::NotPermitted, KillError::NoSuchProcess] {
        for (proc_row, attempt) in killable_rows() {
            let pid = proc_row.pid;
            let w = World::enforcing().with(vec![proc_row]).failing(error);

            let out = w.poll();

            assert_eq!(
                out,
                vec![failed_outcome(
                    pid,
                    TunnelKind::SsmStartSession,
                    Attribution::Ancestry,
                    Some(TAG),
                    error
                )],
                "{error:?} {attempt:?}"
            );
            assert_eq!(w.kills(), vec![attempt], "the attempt was made");
            let audit = w.audit();
            assert_eq!(audit.len(), 1, "{error:?} {attempt:?}: {audit:?}");
            assert_audit_has(
                &audit[0],
                &kill_failed_audit("ssm_start_session", "ancestry", error.as_str()),
            );
            assert!(
                !w.events()
                    .contains(&"env_tunnel_unsanctioned_killed".to_owned()),
                "a failed kill is not a kill: {audit:?}"
            );
            assert_eq!(
                w.notes(),
                vec![frame("ssm_start_session", Some(TAG), "kill_failed")],
                "{error:?} {attempt:?}"
            );
        }
    }
}

#[test]
fn a_kill_that_succeeds_is_still_audited_as_killed_with_no_error() {
    let w = World::enforcing().with(vec![row(320, CLAUDE, 320, SSM)]);

    let out = w.poll();

    assert_eq!(out[0].action, WatcherAction::Killed);
    assert_eq!(out[0].error, None);
    assert_eq!(w.events(), vec!["env_tunnel_unsanctioned_killed"]);
    assert_eq!(
        w.notes(),
        vec![frame("ssm_start_session", Some(TAG), "killed")]
    );
}

#[test]
fn a_tunnel_whose_kill_failed_is_not_attempted_again_on_the_next_polls() {
    // Acted on once, like every other outcome: a signal the system refuses is
    // reported once, not once a second.
    let w = World::enforcing()
        .with(vec![row(320, CLAUDE, 320, SSM)])
        .failing(KillError::NotPermitted);
    assert_eq!(w.poll().len(), 1);

    for _ in 0..3 {
        assert_eq!(w.poll(), vec![]);
    }

    assert_eq!(w.kills(), vec![Kill::Group(320)]);
    assert_eq!(w.audit().len(), 1);
}

#[test]
fn the_words_for_what_the_watcher_did_and_why_a_kill_failed_are_closed() {
    for (action, word) in [
        (WatcherAction::Killed, "killed"),
        (WatcherAction::Seen, "seen"),
        (WatcherAction::KillFailed, "kill_failed"),
        (WatcherAction::Vanished, "vanished"),
    ] {
        assert_eq!(action.as_str(), word);
        assert_eq!(serde_json::to_value(action).unwrap(), json!(word));
    }
    for (error, word) in [
        (KillError::NoSuchProcess, "no_such_process"),
        (KillError::NotPermitted, "not_permitted"),
        (KillError::Refused, "refused"),
        (KillError::Other, "other"),
    ] {
        assert_eq!(error.as_str(), word);
        assert_eq!(serde_json::to_value(error).unwrap(), json!(word));
    }
}

// ── the process is the one that was judged ───────────────────────────────────

/// What the identity reader says of a process that is no longer the one the
/// watcher judged: it left, or its group, executable or start time is another.
fn changed_identities(judged: &ProcIdentity) -> Vec<(&'static str, Option<ProcIdentity>)> {
    vec![
        ("it is gone", None),
        (
            "its group changed",
            Some(ProcIdentity {
                pgid: judged.pgid + 1,
                ..judged.clone()
            }),
        ),
        (
            "its executable changed",
            Some(ProcIdentity {
                comm: "other".to_owned(),
                ..judged.clone()
            }),
        ),
        (
            "its start time changed",
            Some(ProcIdentity {
                start: judged.start + 1,
                ..judged.clone()
            }),
        ),
    ]
}

#[test]
fn a_process_that_is_no_longer_the_one_judged_is_not_signalled() {
    // Between the snapshot and the signal the pid may have been reused.
    for (proc_row, _) in killable_rows() {
        let proc_row = proc_row.with_start(1_000);
        let pid = proc_row.pid;
        for (what, now) in changed_identities(&proc_row.identity()) {
            let w = World::enforcing().with(vec![proc_row.clone()]);
            w.identity_is(pid, now);

            let out = w.poll();

            assert_eq!(
                out,
                vec![outcome(
                    pid,
                    TunnelKind::SsmStartSession,
                    Attribution::Ancestry,
                    Some(TAG),
                    WatcherAction::Vanished
                )],
                "pid {pid}, {what}"
            );
            assert_eq!(w.kills(), vec![], "pid {pid}, {what}: nothing signalled");
            let audit = w.audit();
            assert_eq!(audit.len(), 1, "pid {pid}, {what}: {audit:?}");
            assert_audit_has(&audit[0], &vanished_audit("ssm_start_session", "ancestry"));
            assert_eq!(
                w.notes(),
                vec![frame("ssm_start_session", Some(TAG), "vanished")],
                "pid {pid}, {what}"
            );
        }
    }
}

#[test]
fn a_process_still_the_one_judged_is_killed_after_its_identity_was_read() {
    for (proc_row, attempt) in killable_rows() {
        let pid = proc_row.pid;
        let w = World::enforcing().with(vec![proc_row.with_start(1_000)]);

        let out = w.poll();

        assert_eq!(out[0].action, WatcherAction::Killed, "{attempt:?}");
        assert_eq!(w.kills(), vec![attempt]);
        assert!(
            w.identity_reads().contains(&pid),
            "{attempt:?}: the identity is read before the signal"
        );
    }
}

#[test]
fn the_identity_is_read_only_for_a_process_that_may_be_signalled() {
    // Reported only, whatever the reason: nothing is signalled, so nothing is read.
    let tunnel = || row(320, CLAUDE, 320, SSM);
    let worlds = [
        (
            "observe",
            World::new(Some(WatcherMode::Observe)).with(vec![tunnel()]),
        ),
        ("no policy", World::new(None).with(vec![tunnel()])),
        (
            "unattributed",
            World::enforcing().with(vec![row(900, OPERATOR_SHELL, 900, SSM)]),
        ),
        (
            "controlling terminal",
            World::enforcing()
                .with(vec![row(500, 1, 500, PLUGIN).with_tty(true)])
                .marker(500, TAG),
        ),
        (
            "policy none",
            World::new(Some(WatcherMode::Off)).with(vec![tunnel()]),
        ),
    ];
    for (what, w) in worlds {
        w.poll();

        assert_eq!(w.identity_reads(), Vec::<u32>::new(), "{what}");
        assert_eq!(w.kills(), vec![], "{what}");
    }
}

// ── what is left alone ───────────────────────────────────────────────────────

#[test]
fn a_tunnel_the_broker_started_is_left_alone() {
    let w = World::enforcing()
        .with(vec![row(400, OWN_PID, 400, SSM)])
        .ledgered(&[400]);

    assert_eq!(w.poll(), vec![]);

    w.assert_untouched("the broker's own child");
}

#[test]
fn a_process_under_a_broker_tunnel_is_left_alone() {
    // The session-manager-plugin an `aws ssm start-session` the broker
    // started runs, in its group or one of its own.
    let w = World::enforcing()
        .with(vec![
            row(400, OWN_PID, 400, SSM),
            row(401, 400, 400, PLUGIN),
            row(410, 401, 410, PLUGIN),
        ])
        .ledgered(&[400]);

    assert_eq!(w.poll(), vec![]);

    w.assert_untouched("a descendant of the broker's child");
}

#[test]
fn a_process_in_a_broker_tunnels_group_is_left_alone_even_after_it_was_reparented() {
    let w = World::enforcing()
        .with(vec![row(402, 1, 400, PLUGIN)])
        .ledgered(&[400]);

    assert_eq!(w.poll(), vec![]);

    w.assert_untouched("a reparented member of the broker's group");
}

#[test]
fn an_agent_process_that_joined_a_broker_tunnels_group_is_killed_alone() {
    // Any process in the daemon's session can setpgid(2) into a tunnel's group:
    // sharing the group sanctions nothing an agent session is tied to, and
    // the broker's group is never signalled as a whole.
    let w = World::enforcing()
        .with(vec![
            row(400, OWN_PID, 400, SSM),
            row(620, CLAUDE, 400, SSM),
            row(621, 1, 400, PLUGIN),
        ])
        .marker(621, TAG)
        .ledgered(&[400]);

    let out = w.poll();

    let acted: Vec<(u32, Attribution)> = out.iter().map(|o| (o.pid, o.attribution)).collect();
    assert_eq!(
        acted,
        vec![(620, Attribution::Ancestry), (621, Attribution::EnvMarker)]
    );
    assert_eq!(w.kills(), vec![Kill::Pid(620), Kill::Pid(621)]);
}

#[test]
fn a_broker_tunnel_is_left_alone_even_when_an_agent_session_is_among_its_ancestors() {
    let w = World::enforcing()
        .with(vec![row(400, CLAUDE, 400, SSM), row(401, 400, 400, PLUGIN)])
        .ledgered(&[400]);

    assert_eq!(w.poll(), vec![]);

    w.assert_untouched("sanctioned beats attributed");
}

#[test]
fn processes_that_are_not_tunnels_are_ignored_and_their_environment_is_not_read() {
    let w = World::enforcing()
        .with(vec![
            row(310, CLAUDE, 310, "aws s3 ls"),
            row(311, CLAUDE, 311, "aws ssm describe-sessions"),
            row(312, CLAUDE, 312, "vim session-manager-plugin.txt"),
            row(313, CLAUDE, 313, "grep ssm start-session"),
            row(314, 1, 314, "aws ecs list-tasks"),
            // A broker tunnel and an attributed one: judged without the environment.
            row(400, OWN_PID, 400, SSM),
            row(320, CLAUDE, 320, SSM),
        ])
        .ledgered(&[400]);

    let out = w.poll();

    assert_eq!(out.iter().map(|o| o.pid).collect::<Vec<_>>(), vec![320]);
    assert_eq!(w.kills(), vec![Kill::Group(320)]);
    assert_eq!(
        w.marker_reads(),
        Vec::<u32>::new(),
        "the environment is read only to tell an otherwise unattributed tunnel"
    );
}

#[test]
fn the_daemons_own_process_is_never_acted_on() {
    // Even if it looked like a tunnel and carried a live session's tag.
    let w = World::enforcing().with(vec![]).marker(OWN_PID, TAG);
    let mut table = base();
    table[0] = row(OWN_PID, 1, OWN_PGID, SSM);
    w.set_table(Some(table));

    assert_eq!(w.poll(), vec![]);

    w.assert_untouched("the daemon itself");
}

// ── never signal a group that holds more than the tunnel ─────────────────────

#[test]
fn a_tunnel_in_the_daemons_own_group_is_killed_alone_never_the_group() {
    let w = World::enforcing().with(vec![row(600, CLAUDE, OWN_PGID, SSM)]);

    let out = w.poll();

    assert_eq!(out.len(), 1);
    assert_eq!(out[0].action, WatcherAction::Killed);
    assert_eq!(w.kills(), vec![Kill::Pid(600)]);
}

#[test]
fn a_tunnel_in_group_zero_or_one_is_killed_alone_never_the_group() {
    for pgid in [0, 1] {
        let w = World::enforcing().with(vec![row(601, CLAUDE, pgid, SSM)]);

        let out = w.poll();

        assert_eq!(out.len(), 1, "pgid {pgid}");
        assert_eq!(w.kills(), vec![Kill::Pid(601)], "pgid {pgid}");
    }
}

#[test]
fn a_tunnel_in_its_sessions_group_is_killed_alone_so_the_session_survives() {
    // The session's `claude` leads the group the tunnel is in.
    let w = World::enforcing().with(vec![row(610, CLAUDE, CLAUDE, SSM)]);

    w.poll();

    assert_eq!(w.kills(), vec![Kill::Pid(610)]);
}

#[test]
fn a_tunnel_in_a_group_that_holds_a_session_but_is_not_led_by_it_is_killed_alone_too() {
    // `claude` (pid 300) sits in group 250; the tunnel is in group 250.
    let w = World::enforcing().with(vec![]);
    let mut table = base();
    table[1] = row(CLAUDE, OWN_PID, 250, "claude --print");
    table.push(row(611, CLAUDE, 250, SSM));
    w.set_table(Some(table));

    w.poll();

    assert_eq!(w.kills(), vec![Kill::Pid(611)]);
}

#[test]
fn the_daemons_group_is_never_signalled_as_a_group() {
    let w = World::enforcing().with(vec![
        row(600, CLAUDE, OWN_PGID, SSM),
        row(601, 1, OWN_PGID, PLUGIN),
        row(602, 1, 602, PLUGIN),
    ]);
    let w = w.marker(601, TAG).marker(602, TAG);

    w.poll();

    assert!(
        !w.kills().contains(&Kill::Group(OWN_PGID)),
        "{:?}",
        w.kills()
    );
    assert!(w.kills().contains(&Kill::Group(602)));
}

// ── once per process ─────────────────────────────────────────────────────────

#[test]
fn a_process_is_acted_on_once_however_long_it_runs() {
    let w = World::enforcing().with(vec![
        row(320, CLAUDE, 320, SSM),
        row(900, OPERATOR_SHELL, 900, PLUGIN),
    ]);

    assert_eq!(w.poll().len(), 2);
    let (kills, audit, notes) = (w.kills(), w.audit(), w.notes());

    for _ in 0..3 {
        assert_eq!(w.poll(), vec![], "a second look at the same table");
    }

    assert_eq!(w.kills(), kills);
    assert_eq!(w.audit(), audit);
    assert_eq!(w.notes(), notes);
}

#[test]
fn a_pid_that_left_the_table_and_came_back_is_judged_afresh() {
    let w = World::enforcing().with(vec![row(320, CLAUDE, 320, SSM)]);
    assert_eq!(w.poll().len(), 1);
    let gone = base();
    let back = {
        let mut t = base();
        t.push(row(320, CLAUDE, 320, SSM));
        t
    };

    w.set_table(Some(gone));
    assert_eq!(w.poll(), vec![]);
    w.advance(NOTICE_WINDOW);
    w.set_table(Some(back));
    let again = w.poll();

    assert_eq!(again.len(), 1, "a reused pid is a new process");
    assert_eq!(w.kills(), vec![Kill::Group(320), Kill::Group(320)]);
    assert_eq!(w.audit().len(), 2);
    assert_eq!(w.notes().len(), 2, "the window had passed: told again");
}

#[test]
fn a_pid_taken_over_by_a_new_process_between_two_polls_is_judged_afresh() {
    // The pid never leaves the table, but the process behind it does: its
    // start time differs, so it is not the one already acted on.
    let w = World::enforcing().with(vec![row(320, CLAUDE, 320, SSM).with_start(1)]);
    assert_eq!(w.poll().len(), 1);
    assert_eq!(w.poll(), vec![], "the same process is acted on once");

    let mut table = base();
    table.push(row(320, CLAUDE, 320, SSM).with_start(2));
    w.set_table(Some(table));
    let again = w.poll();

    assert_eq!(again.len(), 1, "a new process behind the same pid");
    assert_eq!(w.kills(), vec![Kill::Group(320), Kill::Group(320)]);
}

// ── one notice per session per window ────────────────────────────────────────
//
// The operator sees the first event for a session at once. Further ones inside
// `NOTICE_WINDOW` of the last notice for that session are audited (and acted
// on) but not sent; the first poll at or after the window has elapsed sends
// ONE notice for them, `count` events strong, with the kind and action of the
// latest. That flush is the start of the poll: it happens whether or not the
// poll finds anything, and whether or not the snapshot could be read. A notice
// sent by a flush starts a new window. The session with no focus tag is a
// session of its own for this.

#[test]
fn a_second_notice_for_a_session_inside_the_window_is_audited_and_acted_on_but_not_sent() {
    let w = World::enforcing().with(vec![row(320, CLAUDE, 320, SSM)]);
    assert_eq!(w.poll().len(), 1);

    w.advance(secs(5));
    w.show(vec![
        row(320, CLAUDE, 320, SSM),
        row(321, CLAUDE, 321, PLUGIN),
    ]);
    let out = w.poll();

    assert_eq!(out.len(), 1, "it is still acted on");
    assert_eq!(w.kills(), vec![Kill::Group(320), Kill::Group(321)]);
    assert_eq!(w.audit().len(), 2, "and still audited");
    assert_eq!(
        w.notes(),
        vec![frame("ssm_start_session", Some(TAG), "killed")],
        "but the operator is told once"
    );
}

#[test]
fn notices_held_back_are_sent_as_one_counted_notice_once_the_window_has_elapsed() {
    let w = World::enforcing();
    let mut table = vec![row(320, CLAUDE, 320, SSM)];
    w.show(table.clone());
    w.poll(); // at 0 s: told at once

    w.at(secs(1));
    table.push(row(321, CLAUDE, 321, PLUGIN));
    w.show(table.clone());
    w.poll();
    w.at(secs(2));
    table.push(row(322, CLAUDE, 322, ECS_EXEC));
    w.show(table.clone());
    w.poll();
    w.set_mode(Some(WatcherMode::Observe));
    w.at(secs(3));
    table.push(row(323, CLAUDE, 323, ECS_RUN));
    w.show(table.clone());
    w.poll(); // the latest held back: ecs_run_task, only seen
    assert_eq!(w.audit().len(), 4);
    assert_eq!(w.notes().len(), 1, "three are held back");

    // One millisecond short of the window since the notice at 0 s: still held.
    w.at(NOTICE_WINDOW - Duration::from_millis(1));
    assert_eq!(w.poll(), vec![], "nothing new");
    assert_eq!(w.notes().len(), 1, "the window has not elapsed");

    w.at(NOTICE_WINDOW);
    assert_eq!(w.poll(), vec![], "nothing new");
    assert_eq!(
        w.notes(),
        vec![
            frame("ssm_start_session", Some(TAG), "killed"),
            frame_n("ecs_run_task", Some(TAG), "seen", 3),
        ],
        "one notice for the three, with the latest's kind and action"
    );

    // Said once: later polls have nothing left to say.
    w.at(NOTICE_WINDOW * 3);
    w.poll();
    assert_eq!(w.notes().len(), 2);
    assert_eq!(w.audit().len(), 4);
}

#[test]
fn held_back_notices_are_sent_even_when_the_snapshot_cannot_be_read() {
    let w = World::enforcing().with(vec![row(320, CLAUDE, 320, SSM)]);
    w.poll();
    w.at(secs(1));
    w.show(vec![
        row(320, CLAUDE, 320, SSM),
        row(321, CLAUDE, 321, PLUGIN),
    ]);
    w.poll();
    w.at(secs(2));
    w.show(vec![
        row(320, CLAUDE, 320, SSM),
        row(321, CLAUDE, 321, PLUGIN),
        row(322, CLAUDE, 322, ECS_EXEC),
    ]);
    w.poll();
    assert_eq!(w.notes().len(), 1);

    w.set_table(None);
    w.at(NOTICE_WINDOW);
    assert_eq!(w.poll(), vec![], "ps failed: nothing to act on");

    assert_eq!(
        w.notes(),
        vec![
            frame("ssm_start_session", Some(TAG), "killed"),
            frame_n("ecs_execute_command", Some(TAG), "killed", 2),
        ]
    );
}

#[test]
fn each_session_has_a_window_of_its_own_and_so_has_no_session() {
    let w = World::enforcing();
    const OTHER_CLAUDE: u32 = 301;
    w.sessions
        .claude
        .lock()
        .unwrap()
        .insert(OTHER_CLAUDE, OTHER_TAG.into());
    w.sessions.live.lock().unwrap().insert(OTHER_TAG.into());
    let mut table = vec![row(OTHER_CLAUDE, OWN_PID, OTHER_CLAUDE, "claude --print")];
    // One more tunnel, shown at `at` seconds.
    let mut add = |w: &World, at: u64, extra: ProcessRow| {
        table.push(extra);
        w.show(table.clone());
        w.at(secs(at));
        w.poll();
    };

    // Each session's first notice goes out at once, at its own time.
    add(&w, 0, row(320, CLAUDE, 320, SSM));
    add(&w, 1, row(330, OTHER_CLAUDE, 330, SSM));
    add(&w, 2, row(900, OPERATOR_SHELL, 900, SSM));
    assert_eq!(
        w.notes(),
        vec![
            frame("ssm_start_session", Some(TAG), "killed"),
            frame("ssm_start_session", Some(OTHER_TAG), "killed"),
            frame("ssm_start_session", None, "seen"),
        ]
    );

    // Held back: two for the first session, one for the second, three for none.
    add(&w, 3, row(321, CLAUDE, 321, PLUGIN));
    add(&w, 4, row(322, CLAUDE, 322, ECS_EXEC));
    add(&w, 5, row(331, OTHER_CLAUDE, 331, PLUGIN));
    add(&w, 6, row(901, OPERATOR_SHELL, 901, SSM));
    add(&w, 7, row(902, OPERATOR_SHELL, 902, PLUGIN));
    add(&w, 8, row(903, OPERATOR_SHELL, 903, ECS_RUN));
    assert_eq!(w.notes().len(), 3, "all of them held back");
    assert_eq!(w.audit().len(), 9, "and all of them audited");

    // Each session's window ends 30 s after its own last notice.
    w.at(secs(30));
    w.poll();
    assert_eq!(
        &w.notes()[3..],
        [frame_n("ecs_execute_command", Some(TAG), "killed", 2)]
    );
    w.at(secs(31));
    w.poll();
    assert_eq!(
        &w.notes()[4..],
        [frame("session_manager_plugin", Some(OTHER_TAG), "killed")]
    );
    w.at(secs(32));
    w.poll();
    assert_eq!(&w.notes()[5..], [frame_n("ecs_run_task", None, "seen", 3)]);
    assert_eq!(w.notes().len(), 6);
}

#[test]
fn a_flushed_notice_starts_a_new_window() {
    let w = World::enforcing();
    w.show(vec![row(320, CLAUDE, 320, SSM)]);
    w.poll(); // 0 s: told at once
    w.at(secs(1));
    w.show(vec![
        row(320, CLAUDE, 320, SSM),
        row(321, CLAUDE, 321, PLUGIN),
    ]);
    w.poll(); // held back

    // At 30 s the held-back one is sent first; a tunnel that appears in that
    // very poll is then inside the window of the notice just sent.
    w.at(NOTICE_WINDOW);
    w.show(vec![
        row(320, CLAUDE, 320, SSM),
        row(321, CLAUDE, 321, PLUGIN),
        row(322, CLAUDE, 322, ECS_EXEC),
    ]);
    assert_eq!(w.poll().len(), 1);
    assert_eq!(
        w.notes(),
        vec![
            frame("ssm_start_session", Some(TAG), "killed"),
            frame("session_manager_plugin", Some(TAG), "killed"),
        ]
    );
    assert_eq!(w.audit().len(), 3);

    w.at(NOTICE_WINDOW * 2 - Duration::from_millis(1));
    w.poll();
    assert_eq!(
        w.notes().len(),
        2,
        "30 s after the flush, not after the first"
    );
    w.at(NOTICE_WINDOW * 2);
    w.poll();
    assert_eq!(
        w.notes()[2..],
        [frame("ecs_execute_command", Some(TAG), "killed")]
    );
}

#[test]
fn a_retry_loop_is_audited_and_killed_every_time_but_told_in_two_notices() {
    // An agent retries a tunnel once a second for half a minute: every attempt
    // is a new pid, the old one gone. Polls at 0 s, 1 s ... 29 s: thirty
    // outcomes; the first is told at once, the other 29 are held back until
    // the poll at 30 s.
    let w = World::enforcing();
    for i in 0..30u32 {
        let pid = 1_000 + i;
        w.show(vec![row(pid, CLAUDE, pid, SSM)]);
        assert_eq!(w.poll().len(), 1, "attempt {i}");
        w.advance(secs(1));
    }

    assert_eq!(w.kills().len(), 30);
    assert_eq!(w.audit().len(), 30);
    assert!(w
        .audit()
        .iter()
        .all(|e| e["event"] == "env_tunnel_unsanctioned_killed"));
    assert_eq!(
        w.notes(),
        vec![frame("ssm_start_session", Some(TAG), "killed")]
    );

    // 30 s in, the tunnel gone and nothing new: the one counted notice.
    w.show(vec![]);
    assert_eq!(w.poll(), vec![]);
    assert_eq!(
        w.notes(),
        vec![
            frame("ssm_start_session", Some(TAG), "killed"),
            frame_n("ssm_start_session", Some(TAG), "killed", 29),
        ]
    );
    let told: u64 = w.notes().iter().map(frame_count).sum();
    assert_eq!(told, 30, "every event is accounted for in a notice");

    w.advance(secs(1));
    w.poll();
    assert_eq!(w.notes().len(), 2, "nothing more to say");
}

// ── a failed snapshot ────────────────────────────────────────────────────────

#[test]
fn a_failed_snapshot_changes_nothing_and_the_next_poll_works() {
    let w = World::enforcing().with(vec![row(320, CLAUDE, 320, SSM)]);
    let table = w.rows.lock().unwrap().clone();

    w.set_table(None);
    assert_eq!(w.poll(), vec![], "ps failed");
    w.assert_untouched("a failed snapshot");

    w.set_table(table.clone());
    assert_eq!(w.poll().len(), 1, "the next poll sees the table");

    // A failure after a pid was acted on does not make it new again.
    w.set_table(None);
    assert_eq!(w.poll(), vec![]);
    w.set_table(table);
    assert_eq!(w.poll(), vec![]);
    assert_eq!(w.kills(), vec![Kill::Group(320)]);
}

// ── the running watcher ──────────────────────────────────────────────────────

fn wait_for(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_started_watcher_polls_on_its_own_until_it_is_stopped() {
    let w = World::enforcing().with(vec![row(320, CLAUDE, 320, SSM)]);

    let handle = Arc::clone(&w.watcher).start();

    assert!(
        wait_for(Duration::from_secs(5), || !w.kills().is_empty()),
        "the watcher never acted"
    );
    // Stopping returns (the thread ended), and a tunnel that appears
    // afterwards is nobody's business.
    handle.stop();
    let acted = w.kills().len();
    let mut table = base();
    table.push(row(320, CLAUDE, 320, SSM));
    table.push(row(321, CLAUDE, 321, SSM));
    w.set_table(Some(table));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(w.kills().len(), acted, "no poll after stop");
    assert_eq!(w.kills(), vec![Kill::Group(320)]);
}

#[test]
fn dropping_the_handle_stops_the_watcher() {
    let w = World::enforcing();
    let handle = Arc::clone(&w.watcher).start();
    drop(handle);

    let mut table = base();
    table.push(row(320, CLAUDE, 320, SSM));
    w.set_table(Some(table));
    std::thread::sleep(Duration::from_millis(200));

    assert_eq!(w.kills(), vec![]);
}

// ── the audit trail and the frame hold closed facts only ─────────────────────

const SECRET_PID: u32 = 7_424_242;

/// A table whose tunnel carries a pid, a target, a path and a host in its
/// argv: none of it may reach the audit or the frame.
fn leaky_rows() -> Vec<ProcessRow> {
    vec![
        row(
            SECRET_PID,
            CLAUDE,
            SECRET_PID,
            "/opt/homebrew/bin/aws ssm --profile secret-profile start-session --target i-0abc1234def567890 --document-name AWS-StartPortForwardingSessionToRemoteHost --parameters host=db.example.internal,portNumber=3306",
        ),
        row(
            SECRET_PID + 1,
            OPERATOR_SHELL,
            SECRET_PID + 1,
            "/usr/local/bin/session-manager-plugin {\"SessionId\":\"secret-session\"} us-east-2 StartSession",
        ),
    ]
}

fn leaky_world(mode: WatcherMode) -> World {
    World::new(Some(mode)).with(leaky_rows())
}

/// Every string in `v` other than `id` and `ts` (random and a timestamp).
fn payload_strings(entry: &Value) -> Vec<String> {
    entry
        .as_object()
        .unwrap()
        .iter()
        .filter(|(k, _)| !matches!(k.as_str(), "id" | "ts"))
        .map(|(_, v)| v.to_string())
        .collect()
}

#[track_caller]
fn assert_closed_facts(text: &str, what: &str) {
    for forbidden in [
        &SECRET_PID.to_string()[..],
        &(SECRET_PID + 1).to_string()[..],
        "secret",
        "i-0abc",
        "db.example",
        "3306",
        "AWS-Start",
        "us-east",
        "wss:",
        "/",
        "homebrew",
    ] {
        assert!(
            !text.contains(forbidden),
            "{what} leaks `{forbidden}`: {text}"
        );
    }
}

#[test]
fn the_audit_rows_and_frames_of_a_poll_hold_closed_facts_only() {
    for mode in [WatcherMode::Enforce, WatcherMode::Observe] {
        let w = leaky_world(mode);

        w.poll();

        let audit = w.audit();
        assert_eq!(audit.len(), 2, "{mode:?}: {audit:?}");
        for entry in &audit {
            for s in payload_strings(entry) {
                assert_closed_facts(&s, &format!("{mode:?} audit row"));
            }
        }
        let notes = w.notes();
        assert_eq!(notes.len(), 2, "{mode:?}: {notes:?}");
        for n in &notes {
            assert_closed_facts(&n.to_string(), &format!("{mode:?} frame"));
            let keys: HashSet<&str> = n.as_object().unwrap().keys().map(String::as_str).collect();
            assert_eq!(
                keys,
                HashSet::from(["type", "kind", "focus_tag", "action"]),
                "{n}"
            );
        }
    }
}

#[test]
fn the_audit_rows_and_frames_of_a_failed_kill_and_a_vanished_process_hold_closed_facts_only() {
    let failed = leaky_world(WatcherMode::Enforce).failing(KillError::NotPermitted);
    let vanished = leaky_world(WatcherMode::Enforce);
    vanished.identity_is(SECRET_PID, None);

    for (what, w, want) in [
        (
            "a failed kill",
            failed,
            "env_tunnel_unsanctioned_kill_failed",
        ),
        (
            "a vanished process",
            vanished,
            "env_tunnel_unsanctioned_vanished",
        ),
    ] {
        w.poll();

        let audit = w.audit();
        assert_eq!(audit.len(), 2, "{what}: {audit:?}");
        assert!(w.events().contains(&want.to_owned()), "{what}: {audit:?}");
        for entry in &audit {
            for s in payload_strings(entry) {
                assert_closed_facts(&s, &format!("{what}: audit row"));
            }
        }
        let notes = w.notes();
        assert_eq!(notes.len(), 2, "{what}: {notes:?}");
        for n in &notes {
            assert_closed_facts(&n.to_string(), &format!("{what}: frame"));
            let keys: HashSet<&str> = n.as_object().unwrap().keys().map(String::as_str).collect();
            assert_eq!(
                keys,
                HashSet::from(["type", "kind", "focus_tag", "action"]),
                "{n}"
            );
        }
    }
}

fn keys_of(entry: &Entry) -> HashSet<String> {
    serde_json::to_value(entry)
        .unwrap()
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect()
}

fn set(keys: &[&str]) -> HashSet<String> {
    keys.iter().map(|k| (*k).to_owned()).collect()
}

#[test]
fn the_killed_event_is_kind_focus_tag_and_attribution_and_nothing_else() {
    let entry = Entry::new(
        Event::EnvTunnelUnsanctionedKilled {
            kind: "ssm_start_session".into(),
            focus_tag: TAG.into(),
            attribution: "ancestry".into(),
        },
        fixed_now(),
    );

    assert_eq!(
        keys_of(&entry),
        set(&["v", "id", "ts", "event", "kind", "focus_tag", "attribution"])
    );
    let v = serde_json::to_value(&entry).unwrap();
    assert_eq!(v["event"], "env_tunnel_unsanctioned_killed");
    assert_eq!(entry.event.kind(), "env_tunnel_unsanctioned_killed");
    assert_eq!(v["kind"], "ssm_start_session");
    assert_eq!(v["focus_tag"], TAG);
    assert_eq!(v["attribution"], "ancestry");
}

#[test]
fn the_kill_failed_event_is_kind_focus_tag_attribution_and_error_and_nothing_else() {
    let entry = Entry::new(
        Event::EnvTunnelUnsanctionedKillFailed {
            kind: "ssm_start_session".into(),
            focus_tag: TAG.into(),
            attribution: "ancestry".into(),
            error: "not_permitted".into(),
        },
        fixed_now(),
    );

    assert_eq!(
        keys_of(&entry),
        set(&[
            "v",
            "id",
            "ts",
            "event",
            "kind",
            "focus_tag",
            "attribution",
            "error"
        ])
    );
    let v = serde_json::to_value(&entry).unwrap();
    assert_eq!(v["event"], "env_tunnel_unsanctioned_kill_failed");
    assert_eq!(entry.event.kind(), "env_tunnel_unsanctioned_kill_failed");
    assert_eq!(v["kind"], "ssm_start_session");
    assert_eq!(v["focus_tag"], TAG);
    assert_eq!(v["attribution"], "ancestry");
    assert_eq!(v["error"], "not_permitted");
}

#[test]
fn the_vanished_event_is_kind_focus_tag_and_attribution_and_nothing_else() {
    let entry = Entry::new(
        Event::EnvTunnelUnsanctionedVanished {
            kind: "session_manager_plugin".into(),
            focus_tag: TAG.into(),
            attribution: "env_marker".into(),
        },
        fixed_now(),
    );

    assert_eq!(
        keys_of(&entry),
        set(&["v", "id", "ts", "event", "kind", "focus_tag", "attribution"])
    );
    let v = serde_json::to_value(&entry).unwrap();
    assert_eq!(v["event"], "env_tunnel_unsanctioned_vanished");
    assert_eq!(entry.event.kind(), "env_tunnel_unsanctioned_vanished");
    assert_eq!(v["kind"], "session_manager_plugin");
    assert_eq!(v["focus_tag"], TAG);
    assert_eq!(v["attribution"], "env_marker");
}

#[test]
fn the_seen_event_leaves_out_the_focus_tag_when_there_is_none() {
    let unattributed = Entry::new(
        Event::EnvTunnelUnsanctionedSeen {
            kind: "session_manager_plugin".into(),
            attribution: "none".into(),
            focus_tag: None,
        },
        fixed_now(),
    );
    let observed = Entry::new(
        Event::EnvTunnelUnsanctionedSeen {
            kind: "ecs_execute_command".into(),
            attribution: "env_marker".into(),
            focus_tag: Some(TAG.into()),
        },
        fixed_now(),
    );

    assert_eq!(
        keys_of(&unattributed),
        set(&["v", "id", "ts", "event", "kind", "attribution"])
    );
    assert_eq!(
        keys_of(&observed),
        set(&["v", "id", "ts", "event", "kind", "attribution", "focus_tag"])
    );
    let v = serde_json::to_value(&observed).unwrap();
    assert_eq!(v["event"], "env_tunnel_unsanctioned_seen");
    assert_eq!(v["focus_tag"], TAG);
    assert_eq!(
        serde_json::to_value(&unattributed).unwrap()["event"],
        "env_tunnel_unsanctioned_seen"
    );
}

#[test]
fn the_new_events_survive_the_audit_log_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let log = Arc::new(AuditLog::open(&dir.path().join("audit")).unwrap());
    let sessions = Arc::new(Sessions::default());
    sessions.claude.lock().unwrap().insert(CLAUDE, TAG.into());
    sessions.live.lock().unwrap().insert(TAG.into());
    let mut table = base();
    table.extend(leaky_rows());
    let mut cfg = WatcherConfig::new(
        Arc::new(Vec::new),
        Arc::new(|| Some(WatcherMode::Enforce)),
        sessions as Arc<dyn AgentSessions>,
        Arc::clone(&log) as Arc<dyn AuditSink>,
        Arc::new(|_: ServerMsg| {}),
    );
    cfg.identity = {
        let table = table.clone();
        Arc::new(move |pid: u32| table.iter().find(|r| r.pid == pid).map(|r| r.identity()))
    };
    cfg.snapshot = Arc::new(move || Some(table.clone()));
    cfg.env_marker = Arc::new(|_: u32| None);
    cfg.killer = Arc::new(Kills::default());
    cfg.own_pid = OWN_PID;
    cfg.own_pgid = OWN_PGID;
    cfg.interval = Duration::from_millis(20);
    let watcher = TunnelWatcher::new(cfg);

    watcher.poll_once();

    let now = Utc::now();
    let entries = log
        .read(
            now - ChronoDuration::days(1)..now + ChronoDuration::days(1),
            &AuditFilter::default(),
        )
        .unwrap();
    let kinds: Vec<&str> = entries.iter().map(|e| e.event.kind()).collect();
    assert_eq!(entries.len(), 2, "{kinds:?}");
    assert!(
        kinds.contains(&"env_tunnel_unsanctioned_killed"),
        "{kinds:?}"
    );
    assert!(kinds.contains(&"env_tunnel_unsanctioned_seen"), "{kinds:?}");
    for entry in std::fs::read_dir(dir.path().join("audit")).unwrap() {
        let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        for line in text.lines() {
            let v: Value = serde_json::from_str(line).unwrap();
            for s in payload_strings(&v) {
                assert_closed_facts(&s, "the audit file");
            }
        }
    }
}

#[test]
fn the_kill_failed_and_vanished_events_survive_the_audit_log_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let log = AuditLog::open(&dir.path().join("audit")).unwrap();
    log.record(Entry::new(
        Event::EnvTunnelUnsanctionedKillFailed {
            kind: "ssm_start_session".into(),
            focus_tag: TAG.into(),
            attribution: "ancestry".into(),
            error: "no_such_process".into(),
        },
        Utc::now(),
    ));
    log.record(Entry::new(
        Event::EnvTunnelUnsanctionedVanished {
            kind: "session_manager_plugin".into(),
            focus_tag: TAG.into(),
            attribution: "env_marker".into(),
        },
        Utc::now(),
    ));

    let now = Utc::now();
    let entries = log
        .read(
            now - ChronoDuration::days(1)..now + ChronoDuration::days(1),
            &AuditFilter::default(),
        )
        .unwrap();

    let mut kinds: Vec<&str> = entries.iter().map(|e| e.event.kind()).collect();
    kinds.sort();
    assert_eq!(
        kinds,
        vec![
            "env_tunnel_unsanctioned_kill_failed",
            "env_tunnel_unsanctioned_vanished"
        ]
    );
}

// ── the notice on the wire ───────────────────────────────────────────────────

#[test]
fn a_notice_carries_a_count_only_when_it_stands_for_more_than_one_event() {
    let notice = |action, count| {
        serde_json::to_value(ServerMsg::EnvTunnelUnsanctioned {
            kind: TunnelKind::SsmStartSession,
            focus_tag: Some(TAG.to_owned()),
            action,
            count,
        })
        .unwrap()
    };

    assert_eq!(
        notice(WatcherAction::KillFailed, 1),
        frame("ssm_start_session", Some(TAG), "kill_failed")
    );
    assert_eq!(
        notice(WatcherAction::Vanished, 29),
        frame_n("ssm_start_session", Some(TAG), "vanished", 29)
    );
}

#[test]
fn a_notice_without_a_count_is_one_event() {
    let old = json!({"type": "env_tunnel_unsanctioned", "kind": "ecs_run_task", "focus_tag": null, "action": "seen"});
    let ServerMsg::EnvTunnelUnsanctioned { count, action, .. } =
        serde_json::from_value(old).unwrap()
    else {
        panic!("not a tunnel notice");
    };
    assert_eq!((count, action), (1, WatcherAction::Seen));

    let counted = json!({"type": "env_tunnel_unsanctioned", "kind": "ecs_run_task", "focus_tag": TAG, "action": "kill_failed", "count": 7});
    let ServerMsg::EnvTunnelUnsanctioned { count, action, .. } =
        serde_json::from_value(counted).unwrap()
    else {
        panic!("not a tunnel notice");
    };
    assert_eq!((count, action), (7, WatcherAction::KillFailed));
}

#[test]
fn the_policy_state_frame_names_what_the_watcher_does_only_when_it_is_asked_to() {
    let state = |watcher| {
        serde_json::to_value(ServerMsg::EnvPolicyState {
            state: "absent".into(),
            reason: None,
            refused: None,
            watcher,
        })
        .unwrap()
    };

    assert_eq!(
        state(None),
        json!({"type": "env_policy_state", "state": "absent"})
    );
    assert_eq!(
        state(Some(watcher_status(None))),
        json!({"type": "env_policy_state", "state": "absent", "watcher": {"mode": "observe", "source": "no_policy"}})
    );
}

// ── reading the environment ──────────────────────────────────────────────────

#[test]
fn the_marker_is_found_in_a_nul_separated_environment() {
    assert_eq!(
        marker_in_environ(b"A=1\0NOSTROMO_AGENT_SESSION=tag\0B=2\0"),
        Some("tag".to_owned())
    );
    assert_eq!(
        marker_in_environ(b"NOSTROMO_AGENT_SESSION=first-one\0B=2\0"),
        Some("first-one".to_owned())
    );
    assert_eq!(
        marker_in_environ(b"A=1\0NOSTROMO_AGENT_SESSION=last\0"),
        Some("last".to_owned()),
        "a last entry may end the block"
    );
    assert_eq!(AGENT_SESSION_ENV, "NOSTROMO_AGENT_SESSION");
}

#[test]
fn an_environment_without_the_marker_has_none() {
    assert_eq!(marker_in_environ(b""), None);
    assert_eq!(marker_in_environ(b"A=1\0B=2\0"), None);
    assert_eq!(marker_in_environ(b"\0\0\0"), None);
}

#[test]
fn only_the_exact_variable_name_counts_as_the_marker() {
    for env in [
        &b"XNOSTROMO_AGENT_SESSION=tag\0"[..],
        b"NOSTROMO_AGENT_SESSION_X=tag\0",
        b"NOSTROMO_AGENT_SESSIONX=tag\0",
        b"nostromo_agent_session=tag\0",
        b"A=NOSTROMO_AGENT_SESSION=tag\0",
        b"NOSTROMO_AGENT_SESSION\0",
        b"A=1\0 NOSTROMO_AGENT_SESSION=tag\0",
    ] {
        assert_eq!(
            marker_in_environ(env),
            None,
            "{}",
            String::from_utf8_lossy(env)
        );
    }
}

/// A macOS `KERN_PROCARGS2` buffer: argc, the executable path, `pad` extra
/// NULs, then the argv strings and the environment strings, each NUL-ended.
fn procargs2(exec: &str, pad: usize, argv: &[&str], env: &[&str]) -> Vec<u8> {
    raw_procargs2(argv.len() as i32, exec, pad, &[argv, env].concat())
}

fn raw_procargs2(argc: i32, exec: &str, pad: usize, strings: &[&str]) -> Vec<u8> {
    let mut b = argc.to_ne_bytes().to_vec();
    b.extend(exec.as_bytes());
    b.push(0);
    b.extend(std::iter::repeat_n(0u8, pad));
    for s in strings {
        b.extend(s.as_bytes());
        b.push(0);
    }
    b
}

#[test]
fn the_marker_is_found_in_a_procargs2_buffer_whatever_the_padding() {
    for pad in [0, 1, 3, 8] {
        let buf = procargs2(
            "/usr/local/bin/session-manager-plugin",
            pad,
            &["session-manager-plugin", "{}", "us-east-2", "StartSession"],
            &["PATH=/usr/bin", "NOSTROMO_AGENT_SESSION=tag", "HOME=/x"],
        );

        assert_eq!(
            marker_in_procargs2(&buf),
            Some("tag".to_owned()),
            "pad {pad}"
        );
    }
}

#[test]
fn a_procargs2_buffer_without_the_marker_has_none() {
    let buf = procargs2("/bin/sh", 2, &["sh", "-c", "true"], &["PATH=/usr/bin"]);

    assert_eq!(marker_in_procargs2(&buf), None);
    assert_eq!(
        marker_in_procargs2(&procargs2("/bin/sh", 1, &["sh"], &[])),
        None,
        "no environment at all"
    );
}

#[test]
fn the_variable_among_the_arguments_is_not_the_marker() {
    // A process can put any text in its own argv; only the environment counts.
    let in_argv = procargs2(
        "/usr/local/bin/session-manager-plugin",
        2,
        &["session-manager-plugin", "NOSTROMO_AGENT_SESSION=evil"],
        &["PATH=/usr/bin"],
    );
    assert_eq!(marker_in_procargs2(&in_argv), None);

    let both = procargs2(
        "/bin/sh",
        2,
        &["sh", "NOSTROMO_AGENT_SESSION=evil"],
        &["NOSTROMO_AGENT_SESSION=real"],
    );
    assert_eq!(marker_in_procargs2(&both), Some("real".to_owned()));
}

#[test]
fn an_argc_larger_than_the_strings_present_is_not_read_into_the_environment() {
    // Claims 5 arguments but holds two strings and then the marker: the marker
    // is then one of the "arguments".
    let buf = raw_procargs2(
        5,
        "/bin/sh",
        1,
        &["sh", "-c", "NOSTROMO_AGENT_SESSION=evil"],
    );

    assert_eq!(marker_in_procargs2(&buf), None);
}

#[test]
fn a_lookalike_name_in_a_procargs2_environment_is_not_the_marker() {
    let buf = procargs2(
        "/bin/sh",
        1,
        &["sh"],
        &[
            "XNOSTROMO_AGENT_SESSION=a",
            "NOSTROMO_AGENT_SESSION_X=b",
            "A=NOSTROMO_AGENT_SESSION=c",
        ],
    );

    assert_eq!(marker_in_procargs2(&buf), None);
}

#[test]
fn a_truncated_procargs2_buffer_has_no_marker_and_does_not_panic() {
    let whole = procargs2(
        "/bin/sh",
        2,
        &["sh", "-c", "true"],
        &["PATH=/usr/bin", "NOSTROMO_AGENT_SESSION=tag"],
    );
    assert_eq!(marker_in_procargs2(&whole), Some("tag".to_owned()));

    for cut in [0, 1, 3, 4, 5, 8, 12, 20] {
        let buf = &whole[..cut.min(whole.len())];
        assert_eq!(marker_in_procargs2(buf), None, "cut at {cut}");
    }
    // Cut inside the variable's own name.
    let at_name = whole
        .windows(b"NOSTROMO_AGENT_SESSION".len())
        .position(|w| w == b"NOSTROMO_AGENT_SESSION")
        .unwrap();
    assert_eq!(marker_in_procargs2(&whole[..at_name + 10]), None);
    // A negative argc.
    assert_eq!(
        marker_in_procargs2(&raw_procargs2(
            -1,
            "/bin/sh",
            1,
            &["NOSTROMO_AGENT_SESSION=x"]
        )),
        None
    );
}

// ── real processes, real process table ───────────────────────────────────────
//
// A copy of `sleep` named `session-manager-plugin` runs under a stub
// "session" shell that is the leader of a session (and so of a process group,
// and with no controlling terminal) of its own, started with setsid(2): a
// group kill can never reach this test, and the environment-marker rule
// applies on a developer's terminal as it does in CI. The real snapshot,
// identity reader and environment reader do the rest; only the session book
// is faked. Three things keep these tests from touching anything else:
//
// - the snapshot is cut down to the test's own stub session and its
//   descendants, so a watcher never sees another test's fake plugin, let
//   alone anything else running on the machine;
// - each test uses a tag of its own, so no two tests are tied to one session;
// - the killer the watcher gets signals only the stub session's own group or a
//   process inside its subtree, and refuses (and records) anything else.

fn have_ps() -> bool {
    Path::new("/bin/ps").exists()
}

/// Is `pid` a running process (a zombie is not)?
fn is_running(pid: u32) -> bool {
    let out = Command::new("/bin/ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("run ps");
    let stat = String::from_utf8_lossy(&out.stdout);
    let stat = stat.trim();
    !stat.is_empty() && !stat.starts_with('Z')
}

static NEXT_TAG: AtomicUsize = AtomicUsize::new(0);

/// A focus tag no other test (in this process or another) uses.
fn unique_tag() -> String {
    format!(
        "cody-fixture-{}-{}",
        std::process::id(),
        NEXT_TAG.fetch_add(1, Ordering::SeqCst)
    )
}

/// The fake plugin, its stub session and their cleanup.
struct RealTunnel {
    _dir: tempfile::TempDir,
    session: Child,
    plugin_pid: u32,
    plugin_path: PathBuf,
}

impl RealTunnel {
    /// `marker`: the value of the agent-session variable the session runs
    /// with (`None`: the variable is removed).
    fn start(marker: Option<&str>) -> RealTunnel {
        let dir = tempfile::tempdir().unwrap();
        let plugin: PathBuf = dir.path().join("session-manager-plugin");
        std::fs::copy("/bin/sleep", &plugin).expect("copy sleep");
        std::fs::set_permissions(&plugin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let pidfile = dir.path().join("plugin.pid");
        let script = format!(
            "'{}' 30 & echo $! > '{}'; wait",
            plugin.display(),
            pidfile.display()
        );
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: between fork and exec only setsid(2) is called: it is
        // async-signal-safe and touches no memory of the parent. The child
        // leads a new session: its own process group, and no controlling
        // terminal. (`process_group(0)` would make setsid fail: a group
        // leader cannot start a session.)
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        match marker {
            Some(tag) => cmd.env(AGENT_SESSION_ENV, tag),
            None => cmd.env_remove(AGENT_SESSION_ENV),
        };
        let session = cmd.spawn().expect("start the stub session");
        let mut tunnel = RealTunnel {
            _dir: dir,
            session,
            plugin_pid: 0,
            plugin_path: plugin,
        };
        assert!(
            wait_for(Duration::from_secs(5), || pidfile.exists()
                && std::fs::read_to_string(&pidfile)
                    .is_ok_and(|t| t.trim().parse::<u32>().is_ok())),
            "the fake plugin did not start"
        );
        tunnel.plugin_pid = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(is_running(tunnel.plugin_pid), "the fake plugin is running");
        tunnel
    }

    fn session_pid(&self) -> u32 {
        self.session.id()
    }
}

impl Drop for RealTunnel {
    fn drop(&mut self) {
        // Only what this test started: the stub session's own group (the stub
        // is its leader: it called setsid before it ran anything).
        let pgid = self.session.id() as i32;
        if pgid > 1 {
            // SAFETY: killpg on the group of a child this test made a session leader.
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
        let _ = self.session.wait();
    }
}

/// A live-session book that knows only the stub session.
struct StubBook {
    claude: Option<(u32, String)>,
    live: String,
}

impl AgentSessions for StubBook {
    fn tag_of_pid(&self, pid: u32) -> Option<String> {
        self.claude
            .as_ref()
            .filter(|(p, _)| *p == pid)
            .map(|(_, t)| t.clone())
    }
    fn is_live_tag(&self, tag: &str) -> bool {
        tag == self.live
    }
}

/// The real process table, only `root` and its descendants.
fn real_subtree(root: u32) -> Option<Vec<ProcessRow>> {
    let rows = real_snapshot()?;
    let mut keep: HashSet<u32> = [root].into();
    loop {
        let before = keep.len();
        for r in &rows {
            if keep.contains(&r.ppid) {
                keep.insert(r.pid);
            }
        }
        if keep.len() == before {
            break;
        }
    }
    Some(rows.into_iter().filter(|r| keep.contains(&r.pid)).collect())
}

/// The real killer, for the stub session's group and the processes inside its
/// subtree only. Anything else is refused and recorded: a test that sees a
/// refusal has found the watcher aiming at something that is not its own.
struct GuardKiller {
    session_pid: u32,
    real: SystemKiller,
    refused: Mutex<Vec<Kill>>,
}

impl GuardKiller {
    fn refuse(&self, kill: Kill) -> Result<(), KillError> {
        self.refused.lock().unwrap().push(kill);
        Err(KillError::Refused)
    }
}

impl Killer for GuardKiller {
    fn kill_group(&self, pgid: u32) -> Result<(), KillError> {
        if pgid == self.session_pid {
            self.real.kill_group(pgid)
        } else {
            self.refuse(Kill::Group(pgid))
        }
    }

    fn kill_pid(&self, pid: u32) -> Result<(), KillError> {
        let inside =
            real_subtree(self.session_pid).is_some_and(|rows| rows.iter().any(|r| r.pid == pid));
        if inside {
            self.real.kill_pid(pid)
        } else {
            self.refuse(Kill::Pid(pid))
        }
    }
}

struct RealWatch {
    audit: Arc<Audit>,
    notes: Arc<Mutex<Vec<Value>>>,
    killer: Arc<GuardKiller>,
    handle: Option<nostromo::env_access::WatcherHandle>,
}

impl RealWatch {
    /// A running watcher that sees only `root` (a test's stub session) and
    /// what runs under it, with the policy `mode` (`None`: no policy).
    fn start(root: u32, book: StubBook, mode: Option<WatcherMode>) -> RealWatch {
        let audit = Arc::new(Audit::default());
        let notes: Arc<Mutex<Vec<Value>>> = Arc::default();
        let killer = Arc::new(GuardKiller {
            session_pid: root,
            real: SystemKiller,
            refused: Mutex::default(),
        });
        let mut cfg = WatcherConfig::new(
            Arc::new(Vec::new),
            Arc::new(move || mode),
            Arc::new(book),
            Arc::clone(&audit) as Arc<dyn AuditSink>,
            {
                let notes = Arc::clone(&notes);
                Arc::new(move |m: ServerMsg| {
                    notes
                        .lock()
                        .unwrap()
                        .push(serde_json::to_value(&m).unwrap())
                })
            },
        );
        cfg.interval = Duration::from_millis(200);
        cfg.snapshot = Arc::new(move || real_subtree(root));
        cfg.killer = Arc::clone(&killer) as Arc<dyn Killer>;
        let handle = Arc::new(TunnelWatcher::new(cfg)).start();
        RealWatch {
            audit,
            notes,
            killer,
            handle: Some(handle),
        }
    }

    fn stop(&mut self) {
        if let Some(h) = self.handle.take() {
            h.stop();
        }
    }

    fn rows(&self, event: &str) -> Vec<Value> {
        self.audit
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e["event"] == event)
            .cloned()
            .collect()
    }

    fn frames(&self, action: &str) -> Vec<Value> {
        self.notes
            .lock()
            .unwrap()
            .iter()
            .filter(|n| n["action"] == action)
            .cloned()
            .collect()
    }

    /// The watcher never aimed a signal at anything outside its test's own
    /// stub session.
    #[track_caller]
    fn assert_aimed_at_nothing_else(&self) {
        assert_eq!(
            self.killer.refused.lock().unwrap().clone(),
            vec![],
            "the watcher tried to signal something that is not this test's own"
        );
    }
}

#[test]
fn a_real_tunnel_started_under_an_agent_session_is_killed_through_its_ancestry() {
    if !have_ps() {
        eprintln!("/bin/ps is not there; skipping");
        return;
    }
    let tag = unique_tag();
    let tunnel = RealTunnel::start(Some(&tag));
    let mut watch = RealWatch::start(
        tunnel.session_pid(),
        StubBook {
            claude: Some((tunnel.session_pid(), tag.clone())),
            live: tag.clone(),
        },
        Some(WatcherMode::Enforce),
    );

    let gone = wait_for(Duration::from_secs(3), || !is_running(tunnel.plugin_pid));
    watch.stop();

    assert!(gone, "the fake plugin is still running");
    let killed = watch.rows("env_tunnel_unsanctioned_killed");
    assert_eq!(killed.len(), 1, "{killed:?}");
    assert_audit_has(
        &killed[0],
        &killed_audit_for(&tag, "session_manager_plugin", "ancestry"),
    );
    assert_eq!(
        watch.frames("killed"),
        vec![frame("session_manager_plugin", Some(&tag), "killed")]
    );
    watch.assert_aimed_at_nothing_else();
}

#[test]
fn a_real_tunnel_whose_environment_names_a_live_session_is_killed_through_its_marker() {
    if !have_ps() {
        eprintln!("/bin/ps is not there; skipping");
        return;
    }
    // The book knows no `claude` pid here: only the environment ties the
    // plugin to the session, read from the real process. The stub session has
    // no controlling terminal, so the marker is enough to kill.
    let tag = unique_tag();
    let tunnel = RealTunnel::start(Some(&tag));
    let mut watch = RealWatch::start(
        tunnel.session_pid(),
        StubBook {
            claude: None,
            live: tag.clone(),
        },
        Some(WatcherMode::Enforce),
    );

    let gone = wait_for(Duration::from_secs(3), || !is_running(tunnel.plugin_pid));
    watch.stop();

    assert!(gone, "the fake plugin is still running");
    let killed = watch.rows("env_tunnel_unsanctioned_killed");
    assert_eq!(killed.len(), 1, "{killed:?}");
    assert_audit_has(
        &killed[0],
        &killed_audit_for(&tag, "session_manager_plugin", "env_marker"),
    );
    watch.assert_aimed_at_nothing_else();
}

#[test]
fn a_real_tunnel_nothing_ties_to_a_session_is_seen_and_left_running() {
    if !have_ps() {
        eprintln!("/bin/ps is not there; skipping");
        return;
    }
    let tunnel = RealTunnel::start(None);
    let mut watch = RealWatch::start(
        tunnel.session_pid(),
        StubBook {
            claude: None,
            live: unique_tag(),
        },
        Some(WatcherMode::Enforce),
    );

    // Let the watcher look at the table several times.
    let seen = wait_for(Duration::from_secs(5), || {
        !watch.rows("env_tunnel_unsanctioned_seen").is_empty()
    });
    std::thread::sleep(Duration::from_millis(800));
    watch.stop();

    assert!(seen, "the watcher never reported the unattributed tunnel");
    assert!(
        is_running(tunnel.plugin_pid),
        "an unattributed tunnel is the operator's own"
    );
    assert!(
        watch.rows("env_tunnel_unsanctioned_killed").is_empty(),
        "nothing here belongs to a session"
    );
    assert!(watch.frames("killed").is_empty());
    watch.assert_aimed_at_nothing_else();
}

#[test]
fn with_no_policy_a_real_tunnel_under_an_agent_session_is_seen_and_left_running() {
    if !have_ps() {
        eprintln!("/bin/ps is not there; skipping");
        return;
    }
    let tag = unique_tag();
    let tunnel = RealTunnel::start(Some(&tag));
    let mut watch = RealWatch::start(
        tunnel.session_pid(),
        StubBook {
            claude: Some((tunnel.session_pid(), tag.clone())),
            live: tag.clone(),
        },
        None,
    );

    let seen = wait_for(Duration::from_secs(5), || {
        !watch.rows("env_tunnel_unsanctioned_seen").is_empty()
    });
    // Several more looks at the table: still nothing to do.
    std::thread::sleep(Duration::from_millis(800));
    watch.stop();

    assert!(seen, "the watcher never reported the tunnel");
    let seen_rows = watch.rows("env_tunnel_unsanctioned_seen");
    assert_eq!(seen_rows.len(), 1, "told once: {seen_rows:?}");
    assert_audit_has(
        &seen_rows[0],
        &json!({"kind": "session_manager_plugin", "attribution": "ancestry", "focus_tag": tag}),
    );
    assert!(
        is_running(tunnel.plugin_pid),
        "with no policy the watcher only observes"
    );
    assert!(watch.rows("env_tunnel_unsanctioned_killed").is_empty());
    assert_eq!(
        watch.frames("seen"),
        vec![frame("session_manager_plugin", Some(&tag), "seen")]
    );
    watch.assert_aimed_at_nothing_else();
}

// ── the real process table: rows and identity ────────────────────────────────

#[test]
fn the_real_snapshot_reads_a_command_line_only_for_a_process_that_could_be_a_tunnel() {
    if !have_ps() {
        eprintln!("/bin/ps is not there; skipping");
        return;
    }
    let tunnel = RealTunnel::start(None);

    let rows = real_snapshot().expect("the process table is readable");

    let plugin = rows
        .iter()
        .find(|r| r.pid == tunnel.plugin_pid)
        .expect("a row for the fake plugin");
    assert!(
        plugin.args.contains(tunnel.plugin_path.to_str().unwrap()),
        "{:?}",
        plugin.args
    );
    assert_eq!(
        match_tunnel(&plugin.args),
        Some(TunnelKind::SessionManagerPlugin)
    );
    assert!(
        is_candidate(&plugin.comm),
        "the kernel's name for it: {:?}",
        plugin.comm
    );
    assert_eq!(plugin.ppid, tunnel.session_pid());
    assert_eq!(
        plugin.pgid,
        tunnel.session_pid(),
        "it is in its session's group"
    );
    assert!(!plugin.tty, "a session of its own has no terminal");

    let stub = rows
        .iter()
        .find(|r| r.pid == tunnel.session_pid())
        .expect("a row for the stub session");
    assert_eq!(stub.pgid, tunnel.session_pid(), "it leads its group");
    assert_eq!(stub.ppid, std::process::id());
    assert!(!stub.tty);
    assert!(!is_candidate(&stub.comm), "{:?}", stub.comm);
    assert_eq!(stub.args, "", "no command line is read for a non-candidate");

    // The rule, for every row there is: only candidates carry their argv.
    assert!(rows.len() > 2);
    for r in rows.iter().filter(|r| !is_candidate(&r.comm)) {
        assert_eq!(r.args, "", "pid {} ({:?})", r.pid, r.comm);
    }
}

#[test]
fn a_real_process_has_the_same_identity_in_the_snapshot_and_when_read_alone() {
    if !have_ps() {
        eprintln!("/bin/ps is not there; skipping");
        return;
    }
    let tunnel = RealTunnel::start(None);
    let rows = real_snapshot().expect("the process table is readable");

    for pid in [tunnel.plugin_pid, tunnel.session_pid()] {
        let row = rows.iter().find(|r| r.pid == pid).expect("a row");
        assert_eq!(real_identity(pid), Some(row.identity()), "pid {pid}");
        assert_eq!(
            real_identity(pid),
            real_identity(pid),
            "the same process reads the same twice"
        );
    }
    let plugin = real_identity(tunnel.plugin_pid).unwrap();
    let stub = real_identity(tunnel.session_pid()).unwrap();
    assert_eq!(plugin.pgid, tunnel.session_pid());
    assert_ne!(plugin, stub);
}

#[test]
fn a_process_that_has_exited_and_been_reaped_has_no_identity() {
    let mut child = Command::new("/bin/sh")
        .args(["-c", "exit 0"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start a throwaway child");
    let pid = child.id();
    child.wait().unwrap();

    assert_eq!(real_identity(pid), None);
}
