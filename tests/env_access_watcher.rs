//! The tunnel watcher (G2w): the daemon kills an SSM/ECS session an agent
//! started outside the broker (for instance from a sourced shell function the
//! production-shell guard never saw as text), and leaves everyone else's alone.
//!
//! Three layers, each tested from the outside:
//!
//! - `match_tunnel`: which command lines are a tunnel process.
//! - `TunnelWatcher::poll_once` against a process table made of data, a fake
//!   set of live agent sessions, a recording killer, audit sink and notifier:
//!   sanctioned, attributed and unattributed processes; enforce, observe and
//!   no policy; the group-kill safety rule; act-once; a failed snapshot.
//! - The audit trail and the wire frame carry closed facts only.
//! - Two real processes (a copy of `sleep` named `session-manager-plugin`,
//!   under a stub "session" shell) against the real process table.
//!
//! Everything is a placeholder (`cody-fixture`, profile `x`, `i-000...`).
//! Nothing calls AWS, and no test signals a process it did not start.
#![cfg(unix)]

use std::collections::{HashMap, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Duration as ChronoDuration, TimeZone, Utc};
use nostromo::approvals::audit::{AuditFilter, AuditLog, Entry, Event};
use nostromo::env_access::broker::AuditSink;
use nostromo::env_access::policy::WatcherMode;
use nostromo::env_access::watcher::{
    marker_in_environ, marker_in_procargs2, match_tunnel, AgentSessions, Attribution, Killer,
    Outcome, ProcessRow, TunnelKind, TunnelWatcher, WatcherAction, WatcherConfig,
    AGENT_SESSION_ENV,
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
    ProcessRow {
        pid,
        ppid,
        pgid,
        args: args.to_owned(),
    }
}

// ── match_tunnel ─────────────────────────────────────────────────────────────

#[test]
fn match_tunnel_recognises_the_tunnel_command_lines() {
    let cases: &[(&str, TunnelKind)] = &[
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
    ];
    for (args, want) in cases {
        assert_eq!(match_tunnel(args), Some(*want), "{args}");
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

// ── the fake world ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kill {
    Group(u32),
    Pid(u32),
}

#[derive(Default)]
struct Kills(Mutex<Vec<Kill>>);

impl Killer for Kills {
    fn kill_group(&self, pgid: u32) {
        self.0.lock().unwrap().push(Kill::Group(pgid));
    }
    fn kill_pid(&self, pid: u32) {
        self.0.lock().unwrap().push(Kill::Pid(pid));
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
    markers: Arc<Mutex<HashMap<u32, String>>>,
    marker_reads: Arc<Mutex<Vec<u32>>>,
    ledger: Arc<Mutex<Vec<u32>>>,
    sessions: Arc<Sessions>,
    kills: Arc<Kills>,
    audit: Arc<Audit>,
    notes: Arc<Mutex<Vec<Value>>>,
    watcher: Arc<TunnelWatcher>,
}

impl World {
    /// One live session (`TAG`, `claude` is pid `CLAUDE`), the daemon, and the
    /// given policy mode (`None`: no policy loaded).
    fn new(mode: Option<WatcherMode>) -> Self {
        let rows: Arc<Mutex<Option<Vec<ProcessRow>>>> = Arc::new(Mutex::new(Some(base())));
        let markers: Arc<Mutex<HashMap<u32, String>>> = Arc::default();
        let marker_reads: Arc<Mutex<Vec<u32>>> = Arc::default();
        let ledger: Arc<Mutex<Vec<u32>>> = Arc::default();
        let mode = Arc::new(Mutex::new(mode));
        let sessions = Arc::new(Sessions::default());
        sessions.claude.lock().unwrap().insert(CLAUDE, TAG.into());
        sessions.live.lock().unwrap().insert(TAG.into());
        let kills = Arc::new(Kills::default());
        let audit = Arc::new(Audit::default());
        let notes: Arc<Mutex<Vec<Value>>> = Arc::default();

        let cfg = WatcherConfig {
            snapshot: {
                let rows = Arc::clone(&rows);
                Arc::new(move || rows.lock().unwrap().clone())
            },
            env_marker: {
                let (markers, reads) = (Arc::clone(&markers), Arc::clone(&marker_reads));
                Arc::new(move |pid: u32| {
                    reads.lock().unwrap().push(pid);
                    markers.lock().unwrap().get(&pid).cloned()
                })
            },
            ledger: {
                let ledger = Arc::clone(&ledger);
                Arc::new(move || ledger.lock().unwrap().clone())
            },
            mode: {
                let mode = Arc::clone(&mode);
                Arc::new(move || *mode.lock().unwrap())
            },
            sessions: Arc::clone(&sessions) as Arc<dyn AgentSessions>,
            killer: Arc::clone(&kills) as Arc<dyn Killer>,
            audit: Arc::clone(&audit) as Arc<dyn AuditSink>,
            notify: {
                let notes = Arc::clone(&notes);
                Arc::new(move |msg: ServerMsg| {
                    notes
                        .lock()
                        .unwrap()
                        .push(serde_json::to_value(&msg).unwrap())
                })
            },
            own_pid: OWN_PID,
            own_pgid: OWN_PGID,
            interval: Duration::from_millis(20),
        };
        let watcher = Arc::new(TunnelWatcher::new(cfg));
        World {
            rows,
            markers,
            marker_reads,
            ledger,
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
        self.kills.0.lock().unwrap().clone()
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
    }
}

fn frame(kind: &str, focus_tag: Option<&str>, action: &str) -> Value {
    json!({"type": "env_tunnel_unsanctioned", "kind": kind, "focus_tag": focus_tag, "action": action})
}

fn killed_audit(kind: &str, attribution: &str) -> Value {
    json!({"event": "env_tunnel_unsanctioned_killed", "kind": kind, "focus_tag": TAG, "attribution": attribution})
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

#[test]
fn with_no_policy_loaded_an_attributed_tunnel_is_still_killed() {
    let w = World::new(None).with(vec![row(320, CLAUDE, 320, SSM)]);

    let out = w.poll();

    assert_eq!(out.len(), 1);
    assert_eq!(out[0].action, WatcherAction::Killed);
    assert_eq!(w.kills(), vec![Kill::Group(320)]);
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
    let notes = w.notes();
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(notes.contains(&frame("ssm_start_session", Some(TAG), "seen")));
    assert!(notes.contains(&frame("session_manager_plugin", Some(TAG), "seen")));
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
    w.set_table(Some(back));
    let again = w.poll();

    assert_eq!(again.len(), 1, "a reused pid is a new process");
    assert_eq!(w.kills(), vec![Kill::Group(320), Kill::Group(320)]);
    assert_eq!(w.audit().len(), 2);
    assert_eq!(w.notes().len(), 2);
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
    let watcher = TunnelWatcher::new(WatcherConfig {
        snapshot: Arc::new(move || Some(table.clone())),
        env_marker: Arc::new(|_: u32| None),
        ledger: Arc::new(Vec::new),
        mode: Arc::new(|| Some(WatcherMode::Enforce)),
        sessions: sessions as Arc<dyn AgentSessions>,
        killer: Arc::new(Kills::default()),
        audit: Arc::clone(&log) as Arc<dyn AuditSink>,
        notify: Arc::new(|_: ServerMsg| {}),
        own_pid: OWN_PID,
        own_pgid: OWN_PGID,
        interval: Duration::from_millis(20),
    });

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
// "session" shell that leads a process group of its own (so a group kill can
// never reach this test). The real snapshot, environment reader and killer
// do the rest; only the session book is faked. The snapshot is cut down to
// the test's own stub session and its descendants: tests run in parallel, and
// a watcher must never see (let alone kill) another test's fake plugin, or
// anything else running on the machine.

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

/// The fake plugin, its stub session and their cleanup.
struct RealTunnel {
    _dir: tempfile::TempDir,
    session: Child,
    plugin_pid: u32,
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
            .stderr(Stdio::null())
            .process_group(0);
        match marker {
            Some(tag) => cmd.env(AGENT_SESSION_ENV, tag),
            None => cmd.env_remove(AGENT_SESSION_ENV),
        };
        let session = cmd.spawn().expect("start the stub session");
        let mut tunnel = RealTunnel {
            _dir: dir,
            session,
            plugin_pid: 0,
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
        // Only what this test started: the stub session's own group.
        let pgid = self.session.id() as i32;
        // SAFETY: killpg on the group of a child this test put in its own group.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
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

struct RealWatch {
    audit: Arc<Audit>,
    notes: Arc<Mutex<Vec<Value>>>,
    handle: Option<nostromo::env_access::WatcherHandle>,
}

/// The real process table, only `root` and its descendants.
fn real_subtree(root: u32) -> Option<Vec<ProcessRow>> {
    let rows = nostromo::env_access::watcher::real_snapshot()?;
    let mut keep: std::collections::HashSet<u32> = [root].into();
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

impl RealWatch {
    /// A running watcher that sees only `root` (a test's stub session) and
    /// what runs under it.
    fn start(root: u32, book: StubBook) -> RealWatch {
        let audit = Arc::new(Audit::default());
        let notes: Arc<Mutex<Vec<Value>>> = Arc::default();
        let mut cfg = WatcherConfig::new(
            Arc::new(Vec::new),
            Arc::new(|| Some(WatcherMode::Enforce)),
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
        let handle = Arc::new(TunnelWatcher::new(cfg)).start();
        RealWatch {
            audit,
            notes,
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
}

#[test]
fn a_real_tunnel_started_under_an_agent_session_is_killed_through_its_ancestry() {
    if !have_ps() {
        eprintln!("/bin/ps is not there; skipping");
        return;
    }
    let tunnel = RealTunnel::start(Some(TAG));
    let mut watch = RealWatch::start(
        tunnel.session_pid(),
        StubBook {
            claude: Some((tunnel.session_pid(), TAG.into())),
            live: TAG.into(),
        },
    );

    let gone = wait_for(Duration::from_secs(3), || !is_running(tunnel.plugin_pid));
    watch.stop();

    assert!(gone, "the fake plugin is still running");
    let killed = watch.rows("env_tunnel_unsanctioned_killed");
    assert_eq!(killed.len(), 1, "{killed:?}");
    assert_audit_has(
        &killed[0],
        &killed_audit("session_manager_plugin", "ancestry"),
    );
    assert_eq!(
        watch.frames("killed"),
        vec![frame("session_manager_plugin", Some(TAG), "killed")]
    );
}

#[test]
fn a_real_tunnel_whose_environment_names_a_live_session_is_killed_through_its_marker() {
    if !have_ps() {
        eprintln!("/bin/ps is not there; skipping");
        return;
    }
    // The book knows no `claude` pid here: only the environment ties the
    // plugin to the session, read from the real process.
    let tunnel = RealTunnel::start(Some(TAG));
    let mut watch = RealWatch::start(
        tunnel.session_pid(),
        StubBook {
            claude: None,
            live: TAG.into(),
        },
    );

    let gone = wait_for(Duration::from_secs(3), || !is_running(tunnel.plugin_pid));
    watch.stop();

    assert!(gone, "the fake plugin is still running");
    let killed = watch.rows("env_tunnel_unsanctioned_killed");
    assert_eq!(killed.len(), 1, "{killed:?}");
    assert_audit_has(
        &killed[0],
        &killed_audit("session_manager_plugin", "env_marker"),
    );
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
            live: TAG.into(),
        },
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
}
