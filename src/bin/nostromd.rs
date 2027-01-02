//! `nostromd` — nostromo IPC daemon
//!
//! Runs as a background process (managed by launchd) and provides shared live
//! state to all TUI instances via a Unix socket:
//!
//! - Tails `~/.claude/activity.jsonl` and fans out `Activity` events.
//! - Polls `mother list --format json` every 2 s and broadcasts `MotherJobs`,
//!   `MotherStatusline`, and `MotherAwaitDetected` events.
//! - Watches the Perri native sources and broadcasts `PerriState` events
//!   whenever the PR queue or current-PR snapshot changes.
//! - Spawns `FredMailboxNativeSource` + `FredCalendarNativeSource` and broadcasts
//!   `FredState` on startup and whenever either watch channel changes.
//! - Owns PTY processes on behalf of TUI clients so they survive TUI restarts.
//! - Removes the socket file on clean exit (SIGTERM / SIGINT).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use nostromo::mdns;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::broadcast;
use tracing::{error, info, warn};
use tracing_appender::rolling;
use tracing_subscriber::{fmt, prelude::*, EnvFilter};

use nostromo::{
    agent_bus::{tail_activity_jsonl, ActivityEvent},
    config::Config,
    data::{
        fred_archive::{self, ArchiveDeps, ArchiveTiming, InstalledWriteConsent},
        fred_archive_overlay::ArchiveOverlay,
        fred_calendar::CalendarSnapshot,
        fred_calendar_native::FredCalendarNativeSource,
        fred_mailbox::MailboxSnapshot,
        fred_mailbox_native::FredMailboxNativeSource,
        fred_needs_you::{self, Freshness, SourceInputs, WakeFlags},
        fred_statusline::StatuslineRefresher,
        fred_wake,
        fred_write_consent::{
            install_fred_write_consent, FredArchiveConsentState, FredWriteConsent,
        },
        perri_pr::PrSnapshots,
        perri_pr_native::PerriPrNativeSource,
        perri_queue::PrQueueSnapshot,
        perri_queue_native::PerriQueueNativeSource,
        teri_todos::TeriTodosNativeSource,
        tickets::TicketProvider,
    },
    ipc::{
        decisions::DecisionRegistry,
        fred_archive_verbs::FredArchiveRow,
        pane_registry::PaneRegistry,
        perri_state::{build_perri_state, WatchPerriStateProvider},
        protocol::ServerMsg,
        Server, SessionManager,
    },
    mcp::{
        daemon_socket_path, write_bridge_mcp_config, DaemonMcpBackend, McpServer, McpSharedState,
    },
    mother::{self, statusline_cache_path, MotherStatus},
};

/// The longest the daemon may take to stop its sessions.
const SHUTDOWN_BUDGET: std::time::Duration = std::time::Duration::from_millis(4500);

#[tokio::main]
async fn main() -> Result<()> {
    // `nostromd remote-shells [--json]`: a client of the running daemon for the
    // controlled-restart guard. It starts nothing, so it comes before logging.
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `nostromd --version`: the version, the commit and the build flavor.
    if matches!(args.first().map(String::as_str), Some("--version" | "-V")) {
        println!("nostromd {}", nostromo::build_info::version_line());
        return Ok(());
    }
    // A daemon the app launched builds its own PATH (a bundled plist cannot name $HOME).
    nostromo::launch_env::apply_app_launch_env();
    if args.first().map(String::as_str) == Some("remote-shells") {
        let code = nostromo::terminal::restart_guard::run(
            &args[1..],
            &nostromo::ipc::default_socket_path(),
        )
        .await;
        std::process::exit(code);
    }

    // ── Logging ───────────────────────────────────────────────────────────────
    let log_dir = daemon_log_dir();
    std::fs::create_dir_all(&log_dir)
        .with_context(|| format!("creating daemon log dir {}", log_dir.display()))?;

    prune_old_logs(&log_dir, 3);
    let file_appender = rolling::daily(&log_dir, "nostromd.log");
    let (non_blocking, _guard) = tracing_appender::non_blocking(file_appender);

    let file_layer = fmt::layer()
        .with_writer(non_blocking)
        .with_ansi(false)
        .json();

    tracing_subscriber::registry()
        .with(nostromo::ipc::tls::quiet_wire_libraries(
            EnvFilter::from_default_env().add_directive(tracing::Level::INFO.into()),
        ))
        .with(file_layer)
        .init();

    info!(
        pid = std::process::id(),
        version = env!("CARGO_PKG_VERSION"),
        commit = nostromo::build_info::GIT_COMMIT,
        flavor = nostromo::build_info::FLAVOR,
        "nostromd starting"
    );

    // ── Config ────────────────────────────────────────────────────────────────
    let config = Config::load(None).context("loading config")?;
    let (enabled_agents, agent_warnings) = config.resolve_agents();
    for w in &agent_warnings {
        warn!("{w}");
    }
    let (huey_config, huey_warnings) = config.resolve_huey();
    // Fred's calendar monitor: on only with its switch and with Fred enabled.
    let (fred_monitor, fred_monitor_warnings) = config.resolve_fred_monitor();
    for w in &fred_monitor_warnings {
        warn!("{w}");
    }
    let calendar_monitor_on = fred_monitor.enabled && enabled_agents.fred;
    if enabled_agents.huey {
        for w in &huey_warnings {
            warn!("{w}");
        }
    }
    info!(enabled = ?enabled_agents.wire_names(), "agents");

    // ── Orphan sweep ────────────────────────────────────────────────────────────
    // CLIs (and the background servers they started) that a previous daemon left
    // running when it died without cleaning up. Runs before this daemon spawns
    // anything, and only touches processes the ledger proves are the same ones.
    // ORDER MATTERS: this must stay above `TerminalManager::new` and `set_run_ledger`
    // (and the IPC server bind), so that when it runs the run manager has no ledger
    // and no runs, and no run of this boot can be mistaken for a leftover.
    // `tests/run_orphan_sweep.rs` (`the_sweep_runs_before_...`) checks the order.
    {
        let store = nostromo::ipc::session_manager::default_store_path();
        let ledger_path = nostromo::ipc::orphans::ledger_path_beside(&store);
        let run_ledger_path = nostromo::ipc::orphans::run_ledger_path_beside(&store);
        let swept = tokio::task::spawn_blocking(move || {
            // Run Command's shells too: a run that prints nothing outlives a
            // daemon that was killed.
            let runs = nostromo::ipc::orphans::sweep(
                &run_ledger_path,
                nostromo::ipc::orphans::SHUTDOWN_GRACE,
            );
            let mut sessions =
                nostromo::ipc::orphans::sweep(&ledger_path, nostromo::ipc::orphans::SHUTDOWN_GRACE);
            sessions.terminated.extend(runs.terminated);
            sessions.dropped += runs.dropped;
            sessions
        })
        .await;
        match swept {
            Ok(r) if !r.terminated.is_empty() || r.dropped > 0 => {
                info!(
                    stopped = r.terminated.len(),
                    dropped = r.dropped,
                    "orphan sweep done"
                );
            }
            Ok(_) => {}
            Err(e) => warn!("orphan sweep failed: {e}"),
        }
    }

    // ── Session manager (persistent stream-json sessions) ──────────────────────
    let session_mgr: Arc<Mutex<SessionManager>> = Arc::new(Mutex::new(SessionManager::new()));
    // The production-shell guard every session runs as its PreToolUse hook.
    // A missing binary fails closed: the hook wrapper blocks every tool call.
    let guard_path = nostromo::approvals::guard::resolve_guard_path();
    if guard_path == std::path::Path::new(nostromo::approvals::guard::GUARD_SENTINEL_PATH) {
        error!("nostromo-guard not found beside nostromd: every agent tool call will be blocked until it is installed");
    } else {
        info!(guard = %guard_path.display(), "production-shell guard");
    }
    session_mgr.lock().unwrap().set_guard_path(guard_path);
    // A session whose Claude login expired holds its failed message instead of
    // losing it (and the queue behind it) to failing turns. The coordinator tells
    // the Mac and watches the Keychain item's modification date: never the secret.
    // The server wires its broadcast channel to it when it binds.
    nostromo::ipc::claude_login::LoginCoordinator::new(std::sync::Arc::new(
        nostromo::ipc::claude_login::KeychainItemDate,
    ))
    .attach(&session_mgr);
    session_mgr
        .lock()
        .unwrap()
        .configure_enabled_agents(enabled_agents);
    // The approval broker: hears every permission request of an approval-capable
    // session, logs it and always answers it. A request found unresolved in the
    // log was pending when the last daemon died; it ends as `restart_crash` before
    // any session can start. Without a broker (the directory can't be made) the
    // sessions' readers deny every request themselves.
    // Kept alive for the daemon's lifetime: it quarantines `rules.json` if anything but
    // the daemon changes it.
    let mut _rules_watcher = None;
    match nostromo::approvals::broker::ApprovalBroker::open(
        &nostromo::approvals::ApprovalsPaths::resolve(),
    ) {
        Ok(broker) => {
            let now = chrono::Utc::now();
            match broker.startup_reconcile(now) {
                Ok(0) => {}
                Ok(n) => warn!(
                    count = n,
                    "permission requests were pending when the daemon last stopped"
                ),
                Err(e) => warn!("approval log reconcile failed: {e}"),
            }
            if let Err(e) = broker.sweep(now) {
                warn!("approval log sweep failed: {e}");
            }
            // The persisted "Always allow…" rules (AP6): load, check the hash, revalidate.
            if let Some(report) = broker.attach_rules_store() {
                match &report.quarantined {
                    Some((reason, _)) => warn!(
                        reason,
                        "the rules file failed its checks: persisted rules are off until reviewed"
                    ),
                    None => info!(
                        active = report.active,
                        inactive = report.inactive,
                        "persisted approval rules loaded"
                    ),
                }
            }
            match broker.start_rules_watcher() {
                Ok(w) => _rules_watcher = Some(w),
                Err(e) => warn!("cannot watch the rules file: {e}"),
            }
            session_mgr.lock().unwrap().configure_approvals(broker);
        }
        Err(e) => error!("approvals unavailable ({e}): every permission request will be denied"),
    }
    // Seed the session-id reverse index from the on-disk store so activity
    // events from sessions spawned by a *previous* daemon process (this one
    // predates a fresh process's in-memory index) still attribute correctly
    // from the first event, not just after this process spawns/restarts them.
    session_mgr.lock().unwrap().seed_reverse_index();
    // Fill the conversation history from the session-id history, once, off-thread.
    session_mgr.lock().unwrap().start_conversation_backfill();
    // A model switch that was waiting for a turn to end when the daemon last
    // stopped will never apply: clear it, with a note, before anything can
    // connect and respawn the session.
    session_mgr.lock().unwrap().clear_persisted_pending();
    // No real session may spawn until the MCP bridge is configured (just below):
    // one started earlier would have no `mcp__nostromo__*` tools for its life.
    session_mgr.lock().unwrap().await_mcp_bridge();

    // ── Pane registry (agent-authored layout) ──────────────────────────────────
    // Single source of truth for every focus's pane tree. Persisted to disk so
    // an assembled layout survives a daemon restart.
    let pane_registry: Arc<Mutex<PaneRegistry>> = Arc::new(Mutex::new(PaneRegistry::new()));

    // ── MCP bridge wiring for spawned sessions ────────────────────────────────
    // Configured here, before the IPC server binds and the crash supervisor
    // starts, so every spawn (client, restore, recovery) carries `--mcp-config`
    // and the NOSTROMO_* identity env. The MCP server itself binds further down.
    let mcp_socket = daemon_socket_path();
    let mcp_config = write_bridge_mcp_config();
    {
        let mut mgr = session_mgr.lock().unwrap();
        match &mcp_config {
            Some(config) => mgr.configure_mcp_bridge(
                Arc::clone(&pane_registry),
                mcp_socket.clone(),
                config.clone(),
            ),
            None => mgr.mcp_bridge_unavailable(),
        }
    }

    // ── Terminal panes ────────────────────────────────────────────────────────
    // Daemon-owned shells. Only the verified Mac app can type into, read,
    // resize, close or restart one (see `nostromo::terminal::access`). What a
    // previous daemon left is settled before anything can connect.
    let terminal_audit = {
        let path = nostromo::terminal::audit::default_path();
        nostromo::terminal::audit::AuditLog::open(&path).unwrap_or_else(|e| {
            // Fail closed: with no audit trail no terminal is opened
            // (`terminal_audit_unavailable`), instead of running unaudited.
            error!(
                path = %path.display(),
                "terminal audit log unavailable, terminals are DISABLED until the daemon restarts with a writable audit log: {e}"
            );
            nostromo::terminal::audit::AuditLog::unavailable()
        })
    };
    let terminals = nostromo::terminal::TerminalManager::new(nostromo::terminal::TerminalConfig {
        audit: terminal_audit,
        store: nostromo::terminal::store::TerminalStore::at(
            nostromo::terminal::store::TerminalStore::default_path(),
        ),
        pane_registry: Some(Arc::clone(&pane_registry)),
    });
    {
        let mut terminals = terminals.lock().unwrap();
        terminals.set_sensitive_tags(session_mgr.lock().unwrap().sensitive_tags());
        // Where the remote-shell vocabulary is read from (per request).
        terminals.set_ecs_paths(nostromo::terminal::ecs::EcsPaths::from_config(
            &config.terminal,
        ));
        terminals.reconcile();
        terminals.set_run_ledger(Arc::new(nostromo::ipc::orphans::ChildLedger::new(
            nostromo::ipc::orphans::run_ledger_path_beside(
                &nostromo::ipc::session_manager::default_store_path(),
            ),
        )));
        // The offer registry hears each session's own stdout (see
        // `nostromo::terminal::offers`) and sweeps what has run out.
        let offers = terminals.offers();
        offers.start_sweeper();
        session_mgr.lock().unwrap().configure_offers(offers);
        terminals.set_idle_policy(nostromo::terminal::idle::IdlePolicy::from_env());
    }
    nostromo::terminal::TerminalManager::start_idle_monitor(&terminals);
    nostromo::terminal::TerminalManager::start_foreground_monitor(&terminals);
    // The real remote-shell launcher: the AWS CLI, run by argv, never through
    // a shell. It is called only after the verified app says Connect.
    {
        let launcher = nostromo::terminal::ecs::AwsEcsLauncher::new(
            &terminals,
            nostromo::terminal::ecs::aws::AwsCliSource::from_config(&config.terminal),
        );
        terminals.lock().unwrap().set_remote_launcher(launcher);
    }

    // ── Environment tunnels (G2) ──────────────────────────────────────────────
    // The root-owned policy is read now (and again only on a reload the
    // operator app confirms); tunnels an earlier run left are swept. Without an
    // audit log there is no broker, and every tunnel request is refused.
    //
    // Once the policy is loaded the tunnel watcher (G2w) starts: every second
    // it kills SSM/ECS processes an agent session started outside the broker
    // (or only reports them: under `watcher = "observe"`, and whenever there
    // is no valid policy). It logs the mode it starts in.
    let mut tunnel_watcher: Option<nostromo::env_access::WatcherHandle> = None;
    let mut env_watcher_status: nostromo::mcp::state::EnvWatcherStatusSource = Arc::new(|| {
        serde_json::to_value(nostromo::env_access::watcher::WatcherStatus::NOT_RUNNING)
            .unwrap_or_default()
    });
    match nostromo::approvals::audit::AuditLog::open(
        nostromo::approvals::ApprovalsPaths::resolve().dir(),
    ) {
        Ok(audit) => {
            let audit: Arc<dyn nostromo::env_access::broker::AuditSink> = Arc::new(audit);
            let mut cfg = nostromo::env_access::BrokerConfig::new(
                nostromo::env_access::PolicyLocation::from_env(),
                nostromo::terminal::ecs::aws::AwsCliSource::from_config(&config.terminal),
                nostromo::env_access::aws_profile::default_dir(),
                Arc::clone(&audit),
            );
            cfg.focus = session_mgr.lock().unwrap().agent_tag_lookup();
            let broker = nostromo::env_access::EnvAccessBroker::start(cfg);
            terminals
                .lock()
                .unwrap()
                .set_env_access(Arc::clone(&broker));

            let (ledger, mode, notify, status) = (
                Arc::clone(&broker),
                Arc::clone(&broker),
                Arc::clone(&broker),
                Arc::clone(&broker),
            );
            env_watcher_status =
                Arc::new(move || serde_json::to_value(status.watcher_status()).unwrap_or_default());
            let watcher = nostromo::env_access::WatcherConfig::new(
                Arc::new(move || ledger.ledgered_pids()),
                Arc::new(move || mode.policy_state().policy().map(|p| p.watcher)),
                session_mgr.lock().unwrap().agent_sessions(),
                audit,
                Arc::new(move |msg| notify.notify_operators(&msg)),
            );
            tunnel_watcher =
                Some(Arc::new(nostromo::env_access::TunnelWatcher::new(watcher)).start());
        }
        Err(e) => warn!("env access: no audit log, so no tunnels: {e}"),
    }

    // ── Decision registry (W6 decision modals) ─────────────────────────────────
    // Shared between the IPC server (routes ClientMsg::DecisionAnswer, tracks
    // Topic::Decision subscribers) and the daemon-hosted MCP backend
    // (nostromo.ask_decision creates requests and blocks on their answer).
    let decisions: Arc<Mutex<DecisionRegistry>> = Arc::new(Mutex::new(DecisionRegistry::new()));
    {
        let mut mgr = session_mgr.lock().unwrap();
        mgr.configure_decisions(Arc::clone(&decisions));
    }

    // ── IPC server (Unix socket) ──────────────────────────────────────────────
    let socket_path = nostromo::ipc::default_socket_path();
    // Only the verified Mac app may answer decisions. In QA mode the isolated
    // QA instance's bundle id is accepted too; the user's daemon never sets it.
    // The flag alone comes from the (user-writable) launchd plist, so it counts
    // only for an isolated QA instance: its own HOME and socket, never the
    // operator's (see `InstanceFacts`).
    let instance = nostromo::env_access::InstanceFacts::from_process();
    let qa_mode = instance.qa_flag && instance.is_qa_instance();
    if instance.qa_flag && !qa_mode {
        warn!(
            "NOSTROMO_QA_DAEMON=1 refused for the operator-app check: this daemon runs on the default \
             HOME or socket, not as an isolated QA instance; only the installed app is accepted"
        );
    }
    if qa_mode {
        warn!(
            "NOSTROMO_QA_DAEMON=1: QA MODE. The QA app bundle ({}) is accepted as the operator app. \
             Never run the user's daemon like this.",
            nostromo::ipc::peer_verify::QA_BUNDLE_ID
        );
    }
    // The installed app's pin (`make mac-install` writes it) sits next to the
    // socket: ~/.nostromo/operator-app.pin for the user, a sibling of the QA
    // daemon's own socket for QA. It is read again on every connection that
    // claims to be the app; this read only reports it.
    let pin_path = socket_path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join(nostromo::ipc::peer_verify::PIN_FILE_NAME);
    #[cfg(target_os = "macos")]
    if nostromo::build_info::FLAVOR == "distributed" {
        // A distributed build never reads the pin file: the operator app is anyone signed by this
        // daemon's own team (see TrustAnchor), the same across updates.
        let anchor = nostromo::ipc::peer_verify::TrustAnchor::for_build(&pin_path);
        match anchor.requirement() {
            Ok(requirement) => {
                info!(%requirement, "operator app anchored on this daemon's own team")
            }
            Err(reason) => warn!(
                %reason,
                "operator app trust unavailable: this daemon has no usable team identifier (not Developer ID signed), so no app can answer decisions"
            ),
        }
    } else {
        match nostromo::ipc::peer_verify::OperatorPin::load(&pin_path) {
            Ok(pin) => info!(
                pin = %pin_path.display(),
                identifier = pin.identifier(),
                cdhashes = pin.cdhashes().len(),
                "operator-app pin parsed"
            ),
            Err(reason) => warn!(
                pin = %pin_path.display(),
                %reason,
                "operator-app pin unusable: no app can answer decisions; run make mac-install (installs, signs and pins the app)"
            ),
        }
    }
    #[cfg(not(target_os = "macos"))]
    info!("operator app verification unavailable on this platform: decisions and approvals cannot be answered here");
    // The operator app must run from the installed path, not just match the
    // pin (the pin file is user-writable). `NOSTROMO_OPERATOR_APP_PATH`, read
    // from THIS process's environment only, overrides it for a dev install.
    // A distributed build ignores the override: it requires the installed path.
    let app_path_env = std::env::var_os(nostromo::ipc::peer_verify::APP_PATH_ENV);
    let app_path_env_set = app_path_env.as_ref().is_some_and(|v| !v.is_empty());
    let verifier = match nostromo::ipc::peer_verify::app_exe_override(
        nostromo::build_info::FLAVOR,
        app_path_env,
    ) {
        Some(path) => {
            warn!(
                path = ?path,
                "{} set: the operator app is accepted from that path instead of {}",
                nostromo::ipc::peer_verify::APP_PATH_ENV,
                nostromo::ipc::peer_verify::INSTALLED_APP_EXE
            );
            nostromo::ipc::peer_verify::MacPeerVerifier::with_app_exe(pin_path, path)
        }
        None => {
            if app_path_env_set {
                warn!(
                    "{} is set but not honoured in a distributed build: the operator app must run from {}",
                    nostromo::ipc::peer_verify::APP_PATH_ENV,
                    nostromo::ipc::peer_verify::INSTALLED_APP_EXE
                );
            }
            nostromo::ipc::peer_verify::MacPeerVerifier::new(pin_path)
        }
    };
    info!(app = %verifier.app_exe().display(), "operator app must run from");

    // ── Perri's review decisions (docs/perri-decisions.md) ─────────────────────
    // The store lives beside the verdict store. Any decision left `posting` by
    // an earlier run is reconciled from GitHub before the server takes a
    // connection (one read pass, bounded; what GitHub cannot answer for now
    // keeps being read in the background). Nothing is ever posted at start.
    // The queue snapshots the run reads are forwarded once the queue is wired.
    let (perri_run_queue_tx, perri_run_queue_rx) = tokio::sync::watch::channel(None);
    {
        let state_root = socket_path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .to_path_buf();
        let host = nostromo::push::local_host_label(config.host_name.as_deref());
        let store = Arc::new(nostromo::data::perri_decisions::DecisionStore::open(
            &state_root,
            &host,
        ));
        let token_path = config.github_token_path.clone();
        let token: nostromo::data::perri_decisions::post::TokenSource = Arc::new(move || {
            nostromo::data::github_client::GithubClient::new(token_path.as_deref())
                .ok()
                .map(|c| c.token)
        });
        let mut engine_config = nostromo::data::perri_decisions::post::EngineConfig::new(
            nostromo::data::github_client::GITHUB_API_BASE.to_string(),
            token,
            Some(config.perri_state_dir()),
        );
        engine_config.phi_repos = perri_decisions_phi_repos(&config);
        // ── Perri's auto mode (docs/perri-auto-mode.md) ─────────────────────
        // Off unless a person turned it on at this Mac (or, on a personal Mac,
        // from an accepted phone after that). It is the engine's gate for an
        // auto post: without it nothing is ever posted without an answer.
        if let Some(warning) = config.perri_auto_warning() {
            warn!("{warning}");
        }
        let auto = nostromo::perri_auto::PerriAuto::open(nostromo::perri_auto::PerriAutoDeps {
            state_root: state_root.clone(),
            host: host.clone(),
            egress: nostromo::perri_auto::HostEgress::of_uplink(
                config
                    .uplink
                    .as_ref()
                    .filter(|_| config.resolved_mode() == nostromo::config::DaemonMode::Satellite)
                    .map(|u| u.egress),
            ),
            perri_enabled: enabled_agents.perri,
            clock: Arc::new(nostromo::perri_auto::SystemClock),
        });
        engine_config.gate = Arc::clone(&auto) as _;
        let engine = nostromo::data::perri_decisions::Engine::new(store, engine_config);
        // Before the reconcile, so what it finds of an auto post is recorded.
        auto.attach_engine(&engine);
        auto.attach_queue(perri_run_queue_rx.clone());
        engine
            .reconcile_on_start(std::time::Duration::from_secs(10))
            .await;
        session_mgr
            .lock()
            .unwrap()
            .configure_perri_decisions(Arc::clone(&engine));
        session_mgr.lock().unwrap().configure_perri_auto(auto);

        // ── Perri's headless queue review ("Runs") ──────────────────────────
        // Built before the server takes a connection: a run an earlier daemon
        // left queued or running is marked failed (`daemon_restarted`) here,
        // and nothing restarts on its own.
        let (run_config, run_warnings) = config.perri_run_settings();
        for w in &run_warnings {
            warn!("{w}");
        }
        info!(
            max_budget_usd = run_config.max_budget_usd,
            max_minutes = run_config.max_minutes,
            model = if run_config.model.is_empty() {
                "(the agent's own)"
            } else {
                run_config.model.as_str()
            },
            "[perri_run] in effect"
        );
        let denials = Arc::new(nostromo::perri_run::DenyCounter::default());
        if let Some(broker) = session_mgr.lock().unwrap().approvals() {
            broker.set_perri_run_denials(Arc::clone(&denials));
        }
        let home = dirs_next::home_dir();
        let runner = nostromo::perri_run::PerriRunner::open(nostromo::perri_run::RunnerDeps {
            host: Arc::new(nostromo::perri_run::SessionManagerRunHost::new(
                Arc::clone(&session_mgr),
                home.clone()
                    .unwrap_or_default()
                    .join(".claude")
                    .join("agents")
                    .join("perri.md"),
            )),
            preflight: Arc::new(nostromo::perri_run::SystemPreflight {
                perri_enabled: enabled_agents.perri,
                github_token_path: config.github_token_path.clone(),
            }),
            engine,
            queue: perri_run_queue_rx,
            state_root,
            scratch_root: None,
            projects_dir: home.map(|h| h.join(".claude").join("projects")),
            config: run_config,
            denials,
        });
        session_mgr.lock().unwrap().configure_perri_run(runner);
    }

    let server = Server::bind(
        &socket_path,
        Arc::clone(&session_mgr),
        config.perri_state_dir(),
        Arc::clone(&decisions),
        Arc::new(verifier),
        qa_mode,
        Arc::clone(&terminals),
    )
    .with_context(|| format!("binding IPC socket at {}", socket_path.display()))?;

    // Auto mode starts once the engine reconciled (above): it considers only the
    // decisions proposed from here on.
    if let Some(auto) = session_mgr.lock().unwrap().perri_auto() {
        auto.attach_device_switch(server.device_perri().subscribe());
        auto.spawn();
    }

    // ── Device sharing ────────────────────────────────────────────────────────
    // Read once from this file. The setting ships off; the app can change it
    // at run time only through the verified local operator app.
    {
        let setting: nostromo::ipc::device_sharing::SharingSetting = config.device_sharing.into();
        // A work satellite publishes nothing about a sensitive session, so the
        // setting has no effect there.
        let work_egress = matches!(
            config.resolved_mode(),
            nostromo::config::DaemonMode::Satellite
        ) && config
            .uplink
            .as_ref()
            .is_some_and(|u| u.egress == nostromo::ipc::devices::Egress::Work);
        info!(
            share_sessions_with_devices = setting.share_sessions_with_devices,
            also_share_remote_shell_sessions = setting.also_share_remote_shell_sessions,
            also_share_unreasoned_marks = setting.also_share_unreasoned_marks,
            "[device_sharing] in effect"
        );
        session_mgr
            .lock()
            .unwrap()
            .sensitive_tags()
            .start_sharing(setting, work_egress);
        if let (Some(hub), Ok(path)) = (server.sharing(), nostromo::config::default_config_path()) {
            hub.set_config_path(path);
        }
    }

    // ── Mode ──────────────────────────────────────────────────────────────────
    // A satellite dials out and binds nothing off-loopback: it is not
    // discoverable, and it has no device registry of its own.
    let satellite = match config.resolved_mode() {
        nostromo::config::DaemonMode::Primary => None,
        nostromo::config::DaemonMode::Satellite => Some(
            // A refused url/pin stops only the uplink (its Mac is told why).
            config
                .satellite_setup_unchecked()
                .context("satellite mode is misconfigured")?,
        ),
    };
    let is_satellite = satellite.is_some();
    // What a device's conversation frames name as this host in their
    // truncation markers (`[truncated: the rest is on <host>]`).
    nostromo::ipc::chat_safe::set_local_host(match &satellite {
        Some(setup) => setup.host.clone(),
        None => nostromo::push::local_host_label(config.host_name.as_deref()),
    });

    // ── PHI repository exemption audit ────────────────────────────────────────
    // The built-in PHI list can only be loosened by an explicit, named
    // `phi_repos_exempt`. When one is in effect, say so, naming the repos and
    // the config file (names only, never content). A satellite reads its
    // `[uplink]` table; a primary reads `[push]`.
    {
        let table = if satellite.is_some() {
            "uplink"
        } else {
            "push"
        };
        let config_file = nostromo::config::default_config_path()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "(unknown)".to_string());
        for ex in config.phi_exemptions().context("phi_repos_exempt")? {
            for w in &ex.warnings {
                warn!(table = ex.table, "{w}");
            }
            if ex.table == table && !ex.exempted.is_empty() {
                info!(
                    table,
                    config = %config_file,
                    "PHI repository exemption active: {} are no longer withheld (phi_repos_exempt)",
                    ex.exempted.join(", ")
                );
            }
        }
    }

    // ── Pane-write policy (agents change panes in their own focus only) ───────
    // Read once, from this config file, and never changed afterwards: no MCP
    // tool, environment variable or network peer can set it (a session that can
    // edit the file and wait for a restart is outside that rule). The QA
    // switch is off unless the operator's file turns it on, and says so loudly.
    let pane_policy = nostromo::mcp::PaneWritePolicy {
        allow_cross_focus: config.qa.allow_cross_focus_pane_writes,
        // Only a satellite's uplink has a PHI scope for what it publishes.
        phi_repos: satellite
            .as_ref()
            .map(|s| s.phi_repos.clone())
            .unwrap_or_default(),
        work_egress: satellite
            .as_ref()
            .is_some_and(|s| s.uplink.egress == nostromo::ipc::devices::Egress::Work),
    };
    if pane_policy.allow_cross_focus {
        let config_file = nostromo::config::default_config_path()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "(unknown)".to_string());
        warn!(
            config = %config_file,
            "[qa] allow_cross_focus_pane_writes is ON: agents may change panes in focuses other than \
             their own (QA only). Content is still withheld from network peers by the stricter of the \
             target and the author's focus. Turn it off by removing the key from the config file."
        );
    }

    // ── Agent visuals policy (nostromo.show_picture) ──────────────────────────
    // Read once from this config file, like the pane-write policy. The flag
    // `primary_shows_visuals` is raised by the uplink while the primary's
    // Welcome lists `agent_visuals_v1`; down, every picture call is refused
    // `primary_not_ready`.
    let visual_policy = nostromo::mcp::VisualPolicy {
        linked: satellite.is_some(),
        egress: satellite
            .as_ref()
            .map_or(nostromo::ipc::devices::Egress::Work, |s| s.uplink.egress),
        share_transcripts: satellite
            .as_ref()
            .is_some_and(|s| s.uplink.share_transcripts),
        share_pictures: satellite.as_ref().is_some_and(|s| s.uplink.share_pictures),
        phi_repos: satellite
            .as_ref()
            .map(|s| s.phi_repos.clone())
            .unwrap_or_default(),
        primary_shows_visuals: Default::default(),
        store: Arc::new(nostromo::visuals::store::VisualStore::open(
            nostromo::visuals::store::VisualStore::default_dir(),
        )),
    };
    {
        // Sweep expired pictures every hour (and at start, when it opened).
        let store = Arc::clone(&visual_policy.store);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(3600));
            loop {
                tick.tick().await;
                let store = Arc::clone(&store);
                let _ = tokio::task::spawn_blocking(move || store.sweep()).await;
            }
        });
    }

    // ── IPC server (TCP — iOS / LAN clients) ──────────────────────────────────
    let mut tcp_addr = config.tcp_listen_addr();
    if satellite.is_some() && !tcp_addr.ip().is_loopback() {
        warn!(
            addr = %tcp_addr,
            "a satellite binds loopback only; ignoring the configured TCP address"
        );
        tcp_addr = nostromo::config::loopback_only(tcp_addr);
    }
    let tcp_listener = tokio::net::TcpListener::bind(tcp_addr)
        .await
        .with_context(|| format!("binding TCP IPC listener at {tcp_addr}"))?;
    let bound_tcp_addr = tcp_listener.local_addr()?;
    info!(addr = %bound_tcp_addr, "IPC TCP listener bound");

    // The TCP listener has no authentication and no encryption. What a peer
    // there may do is default-deny read-only metadata (`peer::network_policy`;
    // the retired Pty verbs do nothing), but that metadata crosses in the clear.
    if !bound_tcp_addr.ip().is_loopback() {
        warn!(
            addr = %bound_tcp_addr,
            "TCP IPC listener is reachable from the network (non-loopback). It has no \
             authentication and no encryption: any host that reaches it can read session \
             and focus metadata (every command is refused). Devices use the WebSocket \
             listener; set NOSTROMD_TCP_ADDR=127.0.0.1:47100 to keep TCP on this machine."
        );
    }

    server.bind_tcp(
        tcp_listener,
        Arc::clone(&session_mgr),
        config.perri_state_dir(),
        Arc::clone(&decisions),
    );

    // ── IPC server (WebSocket — paired devices and satellite Macs) ────────────
    // Authenticated by a per-device bearer token; devices are paired with
    // `nostromo device pair`. Loopback unless the operator opts in.
    if let Some(warning) = config.ws_addr_warning() {
        warn!("{warning}");
    }
    // The device registry, when this primary serves one (keep-awake reads it).
    let mut device_registry: Option<Arc<nostromo::ipc::devices::DeviceRegistry>> = None;
    // Port the device listener is bound and serving on (TLS shares it); `None`
    // when it is off, a satellite, or failed to bind. Advertised via mDNS.
    let mut device_port: Option<u16> = None;
    match config.ws_listen_addr() {
        // A satellite has no registry to serve: its uplink goes out, and its
        // local clients' device verbs are relayed to the primary.
        Some(_) if satellite.is_some() => {
            info!("satellite mode: no WebSocket listener")
        }
        None => info!("WebSocket listener disabled (NOSTROMD_WS_ADDR=off)"),
        Some(ws_addr) => {
            // A busy port or an unreadable device registry must not take down
            // approvals and sessions: log it and run without device features.
            match nostromo::ipc::ws::setup_listener(
                &config,
                ws_addr,
                nostromo::ipc::devices::default_devices_path(),
            )
            .await
            {
                Ok(setup) => {
                    info!(addr = %setup.bound, pair_host = %setup.pair_host, "IPC WebSocket listener bound");
                    device_registry = Some(Arc::clone(setup.hub.registry()));
                    device_port = Some(setup.bound.port());
                    // TLS on the same port, with the daemon's pinned key. A key
                    // that cannot be used turns TLS off (never a new key).
                    let tls_dir = nostromo::ipc::tls::default_tls_dir();
                    let fingerprint =
                        match nostromo::ipc::tls::load_or_create(&tls_dir, chrono::Utc::now()) {
                            Ok(loaded) => {
                                let fingerprint = loaded.identity.fingerprint().to_string();
                                let state = nostromo::ipc::tls::TlsState::new(loaded.identity);
                                nostromo::ipc::tls::spawn_reissue_timer(
                                    Arc::clone(&state),
                                    tls_dir.clone(),
                                );
                                setup.hub.set_tls(state);
                                Some(fingerprint)
                            }
                            Err(e) => {
                                error!("TLS is off for the device listener: {e}");
                                None
                            }
                        };
                    if let Some(kind) = config.devices.require_tls.invalid_type() {
                        error!(
                            "require_tls must be true or false; it is a {kind}: plaintext from the \
                             network is refused until it is fixed"
                        );
                    }
                    setup
                        .hub
                        .set_require_tls(config.devices.require_tls.is_on());
                    setup
                        .hub
                        .set_tv_names_hosts(config.devices.tv.names_hosts.clone());
                    match config.transport_startup_line(setup.bound, fingerprint.as_deref()) {
                        Some((nostromo::config::StartupLevel::Info, line)) => info!("{line}"),
                        Some((nostromo::config::StartupLevel::Warn, line)) => warn!("{line}"),
                        Some((nostromo::config::StartupLevel::Error, line)) => error!("{line}"),
                        None => {}
                    }
                    // What the primary answers to, and holds back for PHI, when a
                    // device answers a decision of one of its own sessions.
                    server.set_primary_decisions_scope(
                        nostromo::push::local_host_label(config.host_name.as_deref()),
                        config
                            .push
                            .as_ref()
                            .map(nostromo::config::PushConfig::resolved_phi_repos)
                            .unwrap_or_else(|| {
                                nostromo::config::PushConfig::default().resolved_phi_repos()
                            }),
                    );
                    server.bind_ws(
                        setup.listener,
                        setup.hub,
                        Arc::clone(&session_mgr),
                        config.perri_state_dir(),
                        Arc::clone(&decisions),
                    );
                }
                Err(e) => error!(
                    addr = %ws_addr,
                    "WebSocket listener and device features are disabled: {e:#}"
                ),
            }
        }
    }

    // ── Push notifications (W13) ──────────────────────────────────────────────
    // Primary only, and only with a `[push]` table. The engine sends straight
    // to Apple (APNs). Satellites send nothing: they stamp facts on frames they
    // already publish.
    if satellite.is_none() {
        if let Some(push) = config.push.clone() {
            let local_host = nostromo::push::local_host_label(config.host_name.as_deref());
            if server.start_push(nostromo::push::config_from_file(push), local_host) {
                info!("push engine started");
            } else {
                info!("push engine not started (disabled, not configured for APNs, or no device registry)");
            }
        }
    }

    // ── mDNS / Bonjour advertising ────────────────────────────────────────────
    // Advertise nostromd on the LAN so iOS clients can discover it without a
    // hardcoded IP.  Failure is non-fatal: some sandboxed or enterprise
    // environments block multicast.  The guard MUST outlive the select! below.
    // A satellite advertises nothing: it must not be discoverable.
    let _mdns_guard = if satellite.is_some() {
        info!("satellite mode: no mDNS advertising");
        None
    } else {
        match mdns::advertise(bound_tcp_addr.port(), device_port) {
            Ok(guard) => {
                info!(
                    port = bound_tcp_addr.port(),
                    ?device_port,
                    "mDNS advertising started (_nostromo._tcp.local.)"
                );
                Some(guard)
            }
            Err(e) => {
                warn!("mDNS advertising unavailable (non-fatal): {e:#}");
                None
            }
        }
    };

    // ── Approvals from devices ────────────────────────────────────────────────
    // Off unless `[devices] approvals_from_devices = true`; only the Mac app's
    // switch (with the operator nonce) changes it while the daemon runs.
    server.device_approvals().configure(
        config.devices.approvals_from_devices,
        nostromo::config::default_config_path().ok(),
    );
    if config.devices.approvals_from_devices {
        info!("approvals from devices are ON (config.toml)");
        if let Some(broker) = session_mgr.lock().unwrap().approvals() {
            broker.record_device_approvals_switched(true, "config");
        }
    }

    // ── Decisions from devices ────────────────────────────────────────────────
    // Off unless `[devices] decisions_from_devices = true`; only the Mac app's
    // switch (with the operator nonce) changes it while the daemon runs.
    server.device_decisions().configure(
        config.devices.decisions_from_devices,
        nostromo::config::default_config_path().ok(),
    );
    if config.devices.decisions_from_devices {
        info!("decisions from devices are ON (config.toml)");
        if let Some(broker) = session_mgr.lock().unwrap().approvals() {
            broker.record_device_decisions_switched(true, "config");
        }
    }

    // ── Perri from devices ────────────────────────────────────────────────────
    // Off unless `[devices] perri_from_devices = true`; only the Mac app's
    // switch (a person's click, with the operator nonce) changes it live.
    server.device_perri().configure(
        config.devices.perri_from_devices,
        nostromo::config::default_config_path().ok(),
    );
    if config.devices.perri_from_devices {
        info!("Perri from devices is ON (config.toml)");
        if let Some(broker) = session_mgr.lock().unwrap().approvals() {
            broker.record_device_perri_switched(true, "config");
        }
    }

    // ── New sessions from devices ─────────────────────────────────────────────
    // Off unless `[devices] sessions_from_devices = true`; only the Mac app's
    // switch (a person's click, with the operator nonce) changes it live.
    server.device_sessions().configure(
        config.devices.sessions_from_devices,
        nostromo::config::default_config_path().ok(),
    );
    if config.devices.sessions_from_devices {
        info!("New sessions from devices is ON (config.toml)");
        if let Some(broker) = session_mgr.lock().unwrap().approvals() {
            broker.record_device_sessions_switched(true, "config");
        }
    }
    // Focuses a device started that no Mac app has seen yet.
    if let Some(dir) = nostromo::config::default_config_path()
        .ok()
        .and_then(|p| p.parent().map(std::path::Path::to_path_buf))
    {
        session_mgr
            .lock()
            .unwrap()
            .configure_device_focus_store(dir.join("device-focuses.json"));
    }

    // ── Satellite uplink ──────────────────────────────────────────────────────
    if let Some(setup) = satellite {
        info!(host = %setup.host, egress = ?setup.uplink.egress, "satellite mode: dialing the primary");
        if let Ok(path) = nostromo::config::default_config_path() {
            server.set_uplink_config_path(path);
        }
        server.set_uplink_visuals(nostromo::ipc::uplink::UplinkVisuals {
            primary_shows_visuals: Arc::clone(&visual_policy.primary_shows_visuals),
            store: Arc::clone(&visual_policy.store),
            share_pictures: setup.uplink.share_pictures,
        });
        server.bind_uplink(
            setup,
            nostromo::config::default_uplink_tag_key_path(),
            Arc::clone(&session_mgr),
            config.perri_state_dir(),
            Arc::clone(&decisions),
        );
    }

    // ── Session crash-recovery supervisor ──────────────────────────────────────
    {
        let session_mgr = Arc::clone(&session_mgr);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(2));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut last_sweep = std::time::Instant::now();
            loop {
                interval.tick().await;
                // The approval log keeps 90 days; the daemon sweeps it at start
                // and then once a day.
                let sweep_due =
                    last_sweep.elapsed() >= std::time::Duration::from_secs(24 * 60 * 60);
                let sweeper = {
                    let mgr = &mut *session_mgr.lock().unwrap();
                    mgr.reap_and_recover();
                    mgr.emit_pending_summaries();
                    mgr.flush_conversation_nudge();
                    sweep_due.then(|| mgr.approvals().cloned()).flatten()
                };
                if sweep_due {
                    last_sweep = std::time::Instant::now();
                }
                // Deleting files is disk work: it runs on the blocking pool, off the
                // session manager's lock.
                if let Some(broker) = sweeper {
                    tokio::task::spawn_blocking(move || {
                        if let Err(e) = broker.sweep(chrono::Utc::now()) {
                            warn!("approval log sweep failed: {e}");
                        }
                    });
                }
            }
        });
    }

    let broadcast_tx = server.tx.clone();
    // Every DecisionRegistry resolution path (answer/timeout/cancel_tag) can
    // now announce a ServerMsg::DecisionResolved so every presenting window —
    // not just the one the operator actually used — learns a request is done
    // (multi-window decision-sheet fix). Must happen here, after `server.tx`
    // exists, not in the registry-construction block above.
    decisions
        .lock()
        .unwrap()
        .configure_broadcast(broadcast_tx.clone());

    // ── Model switching ───────────────────────────────────────────────────────
    // Learn which models the installed CLI offers, now and every 6 h.
    let model_hub = {
        let mut mgr = session_mgr.lock().unwrap();
        mgr.configure_model_broadcast(broadcast_tx.clone());
        mgr.model_hub()
    };
    let sweep_mgr = Arc::clone(&session_mgr);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(nostromo::model::catalog::PROBE_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let _ = nostromo::model::hub::refresh_catalog(&model_hub).await;
            // Forget the model state of focuses long gone (a no-op until the
            // Mac has pushed its focus registry).
            sweep_mgr
                .lock()
                .unwrap()
                .sweep_model_state(chrono::Utc::now());
        }
    });

    // ── Mother jobs channel (spawned early so MCP state and Huey get the live list)
    // Who queued each job: the daemon's own record (`~/.nostromo/mother-origins.json`),
    // checked against the per-focus session history the session manager keeps. The
    // feed annotates every job with it; the session manager feeds it the focus registry.
    let mother_audit = match nostromo::mother::audit::MotherAudit::open(
        &nostromo::mother::audit::default_path(),
    ) {
        Ok(audit) => audit,
        Err(e) => {
            warn!("mother audit unavailable: {e}");
            nostromo::mother::audit::MotherAudit::disabled()
        }
    };
    let origin_book = {
        let mut mgr = session_mgr.lock().unwrap();
        let book = nostromo::mother::OriginBook::open(
            nostromo::mother::OriginBook::path_beside(
                &nostromo::ipc::session_manager::default_store_path(),
            ),
            mgr.session_history(),
            mother_audit.clone(),
        );
        mgr.configure_origin_book(book.clone());
        book
    };
    // Mother job notices: the focus that queued a job hears when it moves
    // (`~/.nostromo/mother-notices.json`). Deliveries go through the session
    // manager; turn events reach the engine's worker thread; a job stamped
    // during a notice turn is notice-born (the loop guard).
    let notice_engine =
        nostromo::mother::notices::NoticeEngine::new(nostromo::mother::notices::NoticeConfig {
            store_path: Some(nostromo::mother::notices::store::path_beside(
                &nostromo::ipc::session_manager::default_store_path(),
            )),
            audit: mother_audit,
            clock: Arc::new(nostromo::mother::notices::SystemClock),
            // The same flag that tells owners about their PRs also claims
            // those PRs and routes the relay's events about them.
            pr_routing: config.authored_prs_auto_tell,
            // A review requested of the user wakes the built-in Perri focus.
            review_wake: config.perri_review_wake,
            // Fred's calendar monitor announces upcoming entries (observers
            // only for now); off by default.
            calendar_lead_minutes: calendar_monitor_on.then_some(fred_monitor.lead_minutes),
            // A focus subscribes to events in `config.toml`, with a standing
            // instruction; off by default.
            subscriptions: config.focus_subscriptions,
            // Peer messages hosted sessions receive are observed (facts only,
            // audited); off by default.
            peer_messages: config.observe_peer_messages,
        });
    nostromo::mother::notices::attach(&notice_engine, &session_mgr);
    // Every open focus keeps a session: the book of focuses the verified app
    // pushed (`~/.nostromo/session-autostart.json`), started staggered once the
    // MCP bridge is configured (above), and woken by a held notice.
    {
        let book_path = nostromo::ipc::session_manager::default_store_path()
            .with_file_name(nostromo::ipc::session_autostart::BOOK_FILE);
        let (autostart, input) = nostromo::ipc::session_autostart_runner::AutostartHandle::new(
            book_path,
            nostromo::ipc::session_autostart::Validator::system(),
            config.session_autostart.resolve(),
        );
        {
            let mut mgr = session_mgr.lock().unwrap();
            mgr.set_lifecycle_hook(autostart.lifecycle_hook());
            mgr.configure_autostart(Arc::clone(&autostart));
        }
        notice_engine.set_not_running_hook(autostart.not_running_hook());
        nostromo::ipc::session_autostart_runner::spawn_runner(
            &autostart,
            input,
            &session_mgr,
            Arc::new(nostromo::mother::notices::SystemClock),
            nostromo::ipc::session_autostart_runner::system_memory(),
        );
        autostart.boot();
    }
    // The subscriptions the user configured: applied now, then followed while
    // the daemon runs. Everything that needs to know which series matter reads
    // this one channel.
    let subscriptions_rx = if config.focus_subscriptions {
        let (set, warnings) = config.resolve_subscriptions();
        for warning in &warnings {
            warn!("{warning}");
        }
        notice_engine.set_subscriptions(&set, warnings.len());
        Some(nostromo::mother::notices::spawn_subscription_reloader(
            nostromo::config::default_config_path().context("locating config.toml")?,
            Arc::new(set),
            Arc::clone(&notice_engine),
        ))
    } else {
        None
    };
    if config.perri_review_wake {
        // The engine tells nothing until it knows the user's login.
        let engine = Arc::clone(&notice_engine);
        let token_path = config.github_token_path.clone();
        tokio::spawn(async move {
            let retry = std::time::Duration::from_secs(60);
            loop {
                // A token that is not there yet may appear: build the client
                // again on each try.
                let Ok(client) =
                    nostromo::data::github_client::GithubClient::new(token_path.as_deref())
                else {
                    tracing::warn!("perri review wake: GitHub client unavailable, retrying");
                    tokio::time::sleep(retry).await;
                    continue;
                };
                match nostromo::data::perri_queue_native::get_authenticated_user(&client).await {
                    Ok(login) => {
                        if !engine.set_review_login(&login) {
                            // Never the login itself.
                            tracing::warn!(
                                "perri review wake: GitHub login not usable, review requests will not wake Perri"
                            );
                        }
                        return;
                    }
                    Err(_) => {
                        tracing::warn!("perri review wake: GitHub login unknown, retrying");
                        tokio::time::sleep(retry).await;
                    }
                }
            }
        });
    }
    {
        let engine = Arc::downgrade(&notice_engine);
        origin_book.set_focus_job_hook(Arc::new(move |job: &str, tag: &str| {
            if let Some(engine) = engine.upgrade() {
                engine.note_job_origin(job, tag);
            }
        }));
    }
    let jobs_feed = nostromo::mother::JobsFeed::new()
        .with_origins(origin_book)
        .with_notices(Arc::clone(&notice_engine));
    session_mgr
        .lock()
        .unwrap()
        .configure_jobs_feed(jobs_feed.clone());
    nostromo::mother::notices::spawn_feed_watcher(Arc::clone(&notice_engine), &jobs_feed);
    nostromo::mother::notices::spawn_publisher(
        Arc::clone(&notice_engine),
        jobs_feed.clone(),
        broadcast_tx.clone(),
        Some(server.subscribe_republish()),
    );

    // ── Daemon-hosted MCP server (agent-driven pane layout) ─────────────────────
    // A disabled agent still hands its consumers a live `watch::Receiver`:
    // a dropped sender makes `changed()` fail at once, and
    // `run_pane_source_broadcaster` exits on that error, which would also kill
    // the staleness ticker for file and ticket panes. So each disabled agent's
    // senders are parked here for the daemon's lifetime.
    let mut spawner = RealAgentSpawner {
        config: config.clone(),
        session_mgr: Arc::clone(&session_mgr),
        broadcast_tx: broadcast_tx.clone(),
        republish_rx: server.subscribe_republish(),
        state_root: socket_path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .to_path_buf(),
        huey_config,
        jobs_feed: jobs_feed.clone(),
        fred_consent_rx: None,
        fred_archive_rx: None,
    };
    let nostromo::agents::WiredAgents {
        perri_queue_rx,
        perri_queue_refresh_tx,
        perri_queue_relay_tx,
        perri_pr_rx,
        perri_pr_refresh_tx,
        fred_mailbox_rx,
        fred_calendar_rx,
        teri_todos_rx,
        work_hub,
        huey,
        huey_rx,
        mut parked,
    } = nostromo::agents::wire_agents(enabled_agents, &mut spawner);
    // Perri's run reads the queue's published snapshots.
    {
        let mut rx = perri_queue_rx.clone();
        tokio::spawn(async move {
            loop {
                let snap = rx.borrow_and_update().clone();
                if perri_run_queue_tx.send(snap).is_err() || rx.changed().await.is_err() {
                    return;
                }
            }
        });
    }
    // Fred's calendar monitor. Its watched-series set is the series the
    // subscriptions name (empty without subscriptions). The Stand-up tab's
    // reader takes a clone of `calendar_view_rx`; until then nothing reads it.
    // With the switch off or Fred disabled no task runs: the view is a parked
    // channel saying why.
    let (watched_series_tx, watched_series_rx) =
        tokio::sync::watch::channel(std::collections::BTreeSet::new());
    let calendar_view_rx = match nostromo::data::calendar_monitor::config::not_set_up_why(
        fred_monitor.enabled,
        enabled_agents.fred,
    ) {
        Some(why) => parked.channel(Arc::new(
            nostromo::data::calendar_monitor::view::CalendarView::not_set_up(why),
        )),
        None => nostromo::data::calendar_monitor::spawn(
            &config,
            fred_monitor,
            Arc::clone(&notice_engine),
            watched_series_rx,
        ),
    };
    // ── Keep-awake (macOS): hold a no-idle-system-sleep assertion while a paired
    // device could need this Mac. `NoPower` (never asserts) off macOS, in the QA
    // daemon, and with NOSTROMO_KEEP_AWAKE=off; no value can force it on.
    let keep_awake = {
        let force_off = std::env::var("NOSTROMO_KEEP_AWAKE").is_ok_and(|v| v == "off");
        if force_off {
            info!("NOSTROMO_KEEP_AWAKE=off: keep-awake never asserts");
        }
        #[cfg(target_os = "macos")]
        let platform: Box<dyn nostromo::data::keep_awake::platform::PowerPlatform> =
            if qa_mode || force_off {
                Box::new(nostromo::data::keep_awake::platform::NoPower)
            } else {
                Box::new(nostromo::data::keep_awake::macos::MacPower::new())
            };
        #[cfg(not(target_os = "macos"))]
        let platform: Box<dyn nostromo::data::keep_awake::platform::PowerPlatform> =
            Box::new(nostromo::data::keep_awake::platform::NoPower);
        let paired: Box<dyn Fn() -> bool + Send + Sync> = if is_satellite {
            let uplink = config.uplink.clone();
            Box::new(move || nostromo::data::keep_awake::satellite_paired(uplink.as_ref()))
        } else {
            let registry = device_registry.clone();
            Box::new(move || nostromo::data::keep_awake::primary_paired(registry.as_deref()))
        };
        let handle = nostromo::data::keep_awake::spawn(nostromo::data::keep_awake::Deps {
            platform,
            enabled: config.keep_awake.enabled,
            config_path: nostromo::config::default_config_path().context("locating config.toml")?,
            paired,
            broadcast_tx: broadcast_tx.clone(),
            epoch_rx: device_registry.as_ref().map(|r| r.subscribe_epoch()),
            timing: Default::default(),
        });
        session_mgr
            .lock()
            .unwrap()
            .configure_keep_awake(handle.clone());
        handle
    };
    // Feed the monitor the series the subscriptions name, only while it runs.
    // Another daemon component (the Stand-up tab's reader) takes a clone of
    // `subscriptions_rx` and calls `calendar_series_for(focus_tag)`: there is
    // no second copy of which series matter.
    if let Some(rx) = subscriptions_rx.clone().filter(|_| {
        nostromo::data::calendar_monitor::config::not_set_up_why(
            fred_monitor.enabled,
            enabled_agents.fred,
        )
        .is_none()
    }) {
        tokio::spawn(async move {
            let mut rx = rx;
            loop {
                let set = rx.borrow_and_update().clone();
                // The monitor re-reads every watched series whenever its channel
                // changes: send only when the series themselves differ.
                watched_series_tx.send_if_modified(|current| {
                    match nostromo::mother::notices::subscription::next_watched(current, &set) {
                        Some(next) => {
                            *current = next;
                            true
                        }
                        None => false,
                    }
                });
                if rx.changed().await.is_err() {
                    break;
                }
            }
        });
    }
    let _subscriptions_rx = subscriptions_rx;
    // Keep the parked senders of disabled agents alive for the daemon's lifetime.
    let _parked = parked;
    let _calendar_view_rx = calendar_view_rx;
    let perri_queue_rx_for_mcp = perri_queue_rx.clone();
    let perri_pr_rx_for_mcp = perri_pr_rx.clone();
    let perri_pr_refresh_tx_for_mcp = perri_pr_refresh_tx.clone();

    // ── agent tracker ─────────────────────────────────────────────────────────
    // State lives beside the daemon's socket (`~/.nostromo`; a QA instance's own
    // directory), so an isolated daemon never shares boards or cursors with the
    // user's. Loading re-reads every bound board; the attach replay sends each
    // bound focus's board, and watchers broadcast edits made outside the daemon.
    let tracker = {
        let state_root = socket_path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .to_path_buf();
        let registry = Arc::new(nostromo::tracker::TrackerRegistry::new(
            nostromo::tracker::RegistryParts::production(state_root, dirs_next::home_dir()),
        ));
        session_mgr
            .lock()
            .unwrap()
            .configure_tracker_frame_provider(registry.clone());
        // What the user changed on a board reaches the agent with its next
        // message (never by starting a turn).
        session_mgr.lock().unwrap().set_turn_note_provider(Arc::new(
            nostromo::tracker::TrackerTurnNotes(registry.clone()),
        ));
        registry.start_watching(broadcast_tx.clone());
        registry.flush(&broadcast_tx);
        // A layout call that drops the tracker pane (the user's close
        // included) leaves the board bound but hidden.
        registry.follow_panes(&pane_registry, broadcast_tx.clone());
        // Live items (T6): bound items follow Mother's job list and their
        // PR's CI with no agent call.
        tokio::spawn(nostromo::tracker::bindings::run_mother_feed(
            registry.clone(),
            broadcast_tx.clone(),
            jobs_feed.clone(),
        ));
        tokio::spawn(nostromo::tracker::ci_poller::run(
            registry.clone(),
            broadcast_tx.clone(),
            config.github_token_path.clone(),
        ));
        registry
    };

    // Hosts the layout/introspection/focus tool surface inside nostromd so that
    // daemon-hosted agent sessions can assemble their own pane workspaces. Pane
    // mutations are applied to `pane_registry` and broadcast as `FocusLayout` /
    // `PaneContent` / `FocusCreated` to all clients. Bind failure is non-fatal —
    // the daemon keeps running without the layout surface.
    // What a ready-to-merge notice says of a PR's place in a plan.
    let mut lambert_joins = None;
    let _mcp_server: Option<McpServer> = match mcp_config {
        Some(_) => {
            // ── ticket provider registry (W4 — curated-agent-views) ─────────────
            // `jira` is always registered; whether it's actually *configured*
            // (credentials resolved) is logged once so a deployment missing
            // ATLASSIAN_* can tell why `ticket` shows are refused, without
            // ever logging the token itself.
            let jira_provider = Arc::new(nostromo::data::tickets::jira::JiraProvider::new(&config));
            info!(
                configured = jira_provider.is_configured(),
                "jira ticket provider"
            );
            let mut ticket_registry = nostromo::data::tickets::TicketRegistry::new();
            ticket_registry.register(jira_provider);
            let tickets = nostromo::mcp::TicketRegistryState {
                registry: Arc::new(ticket_registry),
                cache: Arc::new(nostromo::data::tickets::TicketCache::new(
                    std::time::Duration::from_secs(60),
                )),
            };

            // Huey on: a persisted `huey` focus gets its Report and Context
            // panes bound (or its tree seeded, if it predates them). Off: its
            // bindings stay as they are, unfetched and unreplayed.
            if enabled_agents.huey {
                pane_registry.lock().unwrap().ensure_huey_focus();
            }

            let backend = DaemonMcpBackend {
                pane_registry: Arc::clone(&pane_registry),
                session_mgr: Arc::clone(&session_mgr),
                broadcast_tx: broadcast_tx.clone(),
                perri: nostromo::mcp::PerriDaemonState {
                    state_dir: Some(config.perri_state_dir()),
                    pr_refresh_tx: perri_pr_refresh_tx_for_mcp.clone(),
                    queue_refresh_tx: perri_queue_refresh_tx.clone(),
                    ..Default::default()
                },
                decisions: Arc::clone(&decisions),
                tickets,
                tracker: Arc::clone(&tracker),
                terminals: nostromo::terminal::TerminalAgentApi::new(Arc::clone(&terminals)),
                pane_policy: pane_policy.clone(),
                visuals: visual_policy.clone(),
            };
            let mut state = McpSharedState::for_daemon_with_sources(
                backend,
                nostromo::mcp::DaemonSources {
                    perri_queue_rx: perri_queue_rx_for_mcp,
                    perri_pr_rx: perri_pr_rx_for_mcp,
                    mother: jobs_feed.clone(),
                    fred_mailbox_rx: fred_mailbox_rx.clone(),
                    fred_calendar_rx: fred_calendar_rx.clone(),
                    teri_todos_rx: teri_todos_rx.clone(),
                    work_hub: work_hub.clone(),
                    huey: huey.clone(),
                    huey_rx: huey_rx.clone(),
                    enabled_agents,
                },
            );

            state.keep_awake = Some(keep_awake.clone());
            state.device_hub = Some(server.hub_slot());
            state.client_diag = Some(server.client_diag());
            state.env_watcher = Some(Arc::clone(&env_watcher_status));
            state.plan_sources = Some(Arc::new(
                nostromo::mother::plan_sources::PlanSourceLedger::open(
                    nostromo::mcp::views::config::nostromo_dir().join("lambert"),
                ),
            ));
            match nostromo::lambert_host::tasks::build_host(&config, state.plan_sources.clone()) {
                Ok(host) => {
                    let host = host.with_claude(
                        nostromo::lambert_host::runner::ProcessRunner::new(),
                        Arc::new(nostromo::lambert_host::notifier::ManagerNoticePort::new(
                            &session_mgr,
                        )),
                    );
                    let host = host.with_join_notices(Arc::new(
                        nostromo::lambert_host::notifier::ManagerNoticePort::new(&session_mgr),
                    ));
                    let host = Arc::new(host);
                    state.lambert = Some(Arc::clone(&host));
                    lambert_joins = Some(joins_lookup(Arc::clone(&host)));
                    nostromo::lambert_host::tasks::start(host, state.mother_jobs_rx.clone());
                }
                Err(e) => tracing::warn!(error = %e, "Lambert is off: the engine did not open"),
            }

            // The session manager reads the same bridge registry the MCP server
            // writes, so session lists and attaches can report "tools offline".
            session_mgr
                .lock()
                .unwrap()
                .configure_bridge_registry(Arc::clone(&state.bridges));

            // ── Pane-source liveness (live-pane-sources) ────────────────────────
            // D8: a (re)connecting client is never left staring at an
            // assembled-but-empty workspace — server.rs replays this alongside
            // the existing FocusLayout replay.
            {
                let mut mgr = session_mgr.lock().unwrap();
                mgr.configure_pane_content_provider(Arc::new(
                    nostromo::mcp::pane_sources::McpPaneContentProvider(state.clone()),
                ));
            }
            // D3: repaint every already-bound pane once, immediately — a
            // restarted daemon brings a persisted binding back to life without
            // waiting for the next source change or a client re-running
            // apply_layout.
            nostromo::mcp::pane_sources::repaint_bound_panes(&state);
            // A2UI slice 1: the same for what agents put in panes with no
            // source (a kept json_snapshot), under its stored author.
            nostromo::mcp::pane_sources::repaint_stored_agent_content(&state);
            // D7: keep every bound pane's content live in the background, with
            // no agent/tool-call involved.
            tokio::spawn(nostromo::mcp::pane_sources::run_pane_source_broadcaster(
                state.clone(),
                state.perri_queue_rx.clone(),
                state.perri_pr_rx.clone(),
            ));

            match McpServer::bind(mcp_socket.clone(), state).await {
                Ok(srv) => {
                    info!(socket = %mcp_socket.display(), "daemon MCP server listening");
                    Some(srv)
                }
                Err(e) => {
                    warn!("daemon MCP server unavailable (non-fatal): {e:#}");
                    None
                }
            }
        }
        None => {
            warn!("could not write MCP bridge config; daemon MCP server disabled");
            None
        }
    };

    // ── Activity tailer ───────────────────────────────────────────────────────
    let activity_path = dirs_next::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".claude")
        .join("activity.jsonl");

    let btx_activity = broadcast_tx.clone();
    let session_mgr_for_activity = Arc::clone(&session_mgr);
    tokio::spawn(async move {
        let on_event = move |ev: ActivityEvent| {
            // Resolve attribution, assign `seq`, and defensively re-scrub —
            // all inside `SessionManager::ingest_activity_event` — before
            // broadcasting, so every subscriber sees the same finalized event
            // the daemon's own snapshot/health responses are built from.
            let (finalized, health_update) = {
                let mut mgr = session_mgr_for_activity.lock().unwrap();
                let (finalized, became_ingesting) = mgr.ingest_activity_event_reporting(ev);
                // The first event flips ingestion health; tell connected
                // clients now rather than leaving them on the attach-time
                // verdict ("install the hook") until they reconnect.
                let health_update = became_ingesting.then(|| {
                    nostromo::ipc::server::activity_health_msg(
                        &mgr,
                        nostromo::activity::hook_status::hook_installed(
                            &nostromo::activity::hook_status::default_settings_path(),
                        ),
                    )
                });
                (finalized, health_update)
            };
            if let Some(msg) = health_update {
                let _ = btx_activity.send(msg);
            }
            let _ = btx_activity.send(ServerMsg::Activity(finalized));
        };
        if let Err(e) = tail_activity_jsonl(activity_path, on_event).await {
            tracing::warn!("activity tailer exited: {e:#}");
        }
    });

    // ── github-relay subscriber and Mother's PR tracker ───────────────────────
    // The relay WebSocket triggers an immediate Perri queue refresh on every
    // relevant GitHub event (PR-queue lag from the poll interval, ~60s, to
    // ~3s), and tells Mother when a job's PR merged or closed. The subscriber
    // runs when Perri is enabled or Mother notices are on (it no-ops without
    // relay_url/relay_token). The tracker polls `gh` for the PRs the relay
    // cannot tell us about (other owners, or the relay is down), so it runs
    // either way; it probes nothing while nothing is trackable.
    {
        use nostromo::data::relay_client::{relay_wanted, RelayHub};
        use nostromo::mother::notices::pr_state::{GhProbe, PrTracker, TokioRunner};
        // The event plane (the notice engine's hub) is the relay's one
        // consumer: the tracker feeds it every relay signal. Perri's queue and
        // the authored-PR list observe the plane, and get exactly what a
        // subscriber of the relay itself would.
        let mut hub = RelayHub::new();
        let perri_wants_relay = perri_queue_relay_tx.is_some();
        if let Some(relay_tx) = perri_queue_relay_tx {
            notice_engine.observe_github(relay_tx);
        }
        let signals = hub.channel();
        let tracker = PrTracker::new(
            Arc::clone(&notice_engine),
            Arc::new(GhProbe::new(
                Arc::new(TokioRunner),
                nostromo::perri_cli::gh_bin(),
            )),
            hub.status(),
            Arc::new(nostromo::mother::notices::SystemClock),
        );
        tracker.spawn(signals);
        let authored_relay_rx = config
            .authored_prs_enabled
            .then(|| notice_engine.github_events());
        let relay_status = hub.status();
        if relay_wanted(
            perri_wants_relay,
            notice_engine.enabled(),
            config.authored_prs_enabled,
        ) {
            nostromo::data::relay_client::spawn(config.clone(), hub);
        }
        let changes_source = authored_relay_rx.map(|relay_rx| {
            start_authored_prs(
                &config,
                relay_rx,
                relay_status,
                jobs_feed.jobs_rx(),
                &session_mgr,
                broadcast_tx.clone(),
                server.subscribe_republish(),
                socket_path
                    .parent()
                    .unwrap_or_else(|| std::path::Path::new("."))
                    .to_path_buf(),
                &notice_engine,
                lambert_joins,
            )
        });
        // Each Mac's open PRs for paired devices (`gate: off` when disabled).
        server.configure_changes(
            changes_source,
            config
                .uplink
                .as_ref()
                .is_some_and(|u| u.egress == nostromo::ipc::devices::Egress::Work),
        );
    }

    // ── Mother pollers ────────────────────────────────────────────────────────
    // (`jobs_feed` was created earlier so the MCP state shares the poller's channel.)
    let btx_mother = broadcast_tx.clone();
    let sensitive_tags = session_mgr.lock().unwrap().sensitive_tags();
    tokio::spawn(run_mother_pollers(
        btx_mother,
        jobs_feed.clone(),
        sensitive_tags.clone(),
    ));

    // ── Mother peek poller ────────────────────────────────────────────────────
    let btx_peek = broadcast_tx.clone();
    tokio::spawn(run_peek_poller(
        btx_peek,
        jobs_feed.jobs_rx(),
        sensitive_tags,
    ));

    // ── SIGTERM / SIGINT ──────────────────────────────────────────────────────
    let mut sigterm = signal(SignalKind::terminate())?;
    let mut sigint = signal(SignalKind::interrupt())?;

    tokio::select! {
        _ = sigterm.recv() => info!("received SIGTERM"),
        _ = sigint.recv()  => info!("received SIGINT"),
    }

    info!("nostromd shutting down; killing all sessions");

    // Release the power assertion first (the OS drops it at process exit anyway).
    keep_awake.release_now().await;

    // The tunnel watcher stops first, then every environment tunnel closes
    // with the daemon (SIGTERM, then SIGKILL).
    if let Some(watcher) = tunnel_watcher.take() {
        watcher.stop();
    }
    let env_access = terminals
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .env_access();
    if let Some(broker) = env_access {
        broker.shutdown().await;
    }

    // Kill all child processes cleanly before exiting.
    {
        // A poisoned lock is recovered: nothing may stop the runs below from ending.
        let mut mgr = session_mgr.lock().unwrap_or_else(|e| e.into_inner());
        // First, tell every agent with a permission request pending that it was
        // not approved (and give it a moment to hear it).
        let started = std::time::Instant::now();
        mgr.prepare_shutdown(std::time::Duration::from_secs(2));
        // Sessions get SIGTERM, then SIGKILL after the grace. The whole shutdown
        // stays within SHUTDOWN_BUDGET: the grace is what the denials left over.
        let grace = nostromo::ipc::orphans::SHUTDOWN_GRACE.min(
            SHUTDOWN_BUDGET.saturating_sub(started.elapsed() + nostromo::ipc::orphans::REAP_WAIT),
        );
        mgr.kill_all_on_shutdown_with_grace(grace);
    }
    // Every terminal's shell ends with the daemon; the records stay, so the
    // next daemon shows them ended (`daemon_stopped`).
    nostromo::terminal::TerminalManager::shutdown_shared(&terminals);

    // `server` drop impl removes the socket file.
    drop(server);
    Ok(())
}

// ── mother pollers ────────────────────────────────────────────────────────────

async fn run_mother_pollers(
    tx: broadcast::Sender<ServerMsg>,
    jobs_feed: nostromo::mother::JobsFeed,
    sensitive: nostromo::ipc::peer::SensitiveTags,
) {
    let tx2 = tx.clone();
    tokio::join!(
        run_statusline_watcher(tx),
        run_job_poller(tx2, jobs_feed, sensitive),
    );
}

async fn run_statusline_watcher(tx: broadcast::Sender<ServerMsg>) {
    let path: PathBuf = statusline_cache_path();

    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let (notify_tx, mut notify_rx) = tokio::sync::mpsc::channel::<()>(16);

    use notify::{RecursiveMode, Watcher};

    let watch_dir = path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("/tmp"))
        .to_path_buf();

    let cache_path_clone = path.clone();
    let watcher_result =
        notify::recommended_watcher(move |res: notify::Result<notify::Event>| match res {
            Ok(ev) => {
                if ev.paths.iter().any(|p| p == &cache_path_clone) {
                    let _ = notify_tx.blocking_send(());
                }
            }
            Err(e) => tracing::warn!("statusline notify error: {e}"),
        });

    let mut watcher = match watcher_result {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!("could not create statusline watcher: {e}");
            return;
        }
    };

    if let Err(e) = watcher.watch(&watch_dir, RecursiveMode::NonRecursive) {
        tracing::warn!("could not watch statusline dir: {e}");
        return;
    }

    let _ = tx.send(ServerMsg::MotherStatusline(MotherStatus::load()));

    while notify_rx.recv().await.is_some() {
        let _ = tx.send(ServerMsg::MotherStatusline(MotherStatus::load()));
    }
}

/// How often the job poller lists Mother's jobs.
const MOTHER_POLL_INTERVAL: tokio::time::Duration = tokio::time::Duration::from_secs(2);
/// The poll interval once `mother` is known to be missing from `PATH`.
const MOTHER_UNAVAILABLE_INTERVAL: tokio::time::Duration = tokio::time::Duration::from_secs(60);

/// The job poller's tick: every `MOTHER_POLL_INTERVAL` while `mother` works,
/// every `MOTHER_UNAVAILABLE_INTERVAL` (first tick a full period away) once it
/// is known to be missing.
fn mother_poll_interval(unavailable: bool) -> tokio::time::Interval {
    let mut interval = if unavailable {
        tokio::time::interval_at(
            tokio::time::Instant::now() + MOTHER_UNAVAILABLE_INTERVAL,
            MOTHER_UNAVAILABLE_INTERVAL,
        )
    } else {
        tokio::time::interval(MOTHER_POLL_INTERVAL)
    };
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    interval
}

async fn run_job_poller(
    tx: broadcast::Sender<ServerMsg>,
    jobs_feed: nostromo::mother::JobsFeed,
    sensitive: nostromo::ipc::peer::SensitiveTags,
) {
    let mut seen_awaiting: HashSet<String> = HashSet::new();
    let mut last_states: HashMap<String, String> = HashMap::new();

    let mut interval = mother_poll_interval(false);
    // Set once `mother` is found missing from PATH: we warn a single time and
    // poll at `MOTHER_UNAVAILABLE_INTERVAL` until it shows up.
    let mut mother_unavailable = false;

    loop {
        interval.tick().await;

        // Ticket taken BEFORE the list starts: a mutator's refresh that starts
        // later and finishes first wins, and this (older) result is dropped.
        let ticket = jobs_feed.begin();
        match mother::list_jobs_counted().await {
            Ok((jobs, skipped)) => {
                if mother_unavailable {
                    tracing::info!("mother CLI is available again; polling every 2 s");
                    mother_unavailable = false;
                    interval = mother_poll_interval(false);
                }
                tracing::debug!(count = jobs.len(), skipped, "mother poll ok");
                // A job queued from a work item is registered work-derived
                // before anything about it is published or broadcast.
                sensitive.note_jobs(&jobs);
                for job in &jobs {
                    let prev_state = last_states
                        .get(&job.id)
                        .map(|s| s.as_str())
                        .unwrap_or("unknown");

                    if job.is_awaiting()
                        && !seen_awaiting.contains(&job.id)
                        && (prev_state != "awaiting" || !last_states.contains_key(&job.id))
                    {
                        seen_awaiting.insert(job.id.clone());
                        let _ = tx.send(ServerMsg::MotherAwaitDetected(Box::new(job.clone())));
                    }

                    if !job.is_awaiting() {
                        seen_awaiting.remove(&job.id);
                    }

                    last_states.insert(job.id.clone(), job.state.clone());
                }

                // Publish live job list to the peek poller and MCP readers, unless a
                // newer list (e.g. a mutator's refresh) already landed; then do not
                // re-broadcast the older state either.
                // The jobs come back annotated with their origin: broadcast what readers see.
                let Some(jobs) = jobs_feed.publish_annotated_at(ticket, jobs, skipped) else {
                    tracing::debug!(
                        "mother poll result superseded by a newer list; skipping publish"
                    );
                    continue;
                };

                match tx.send(ServerMsg::MotherJobs { jobs, host: None }) {
                    Ok(n) => tracing::debug!(receivers = n, "MotherJobs broadcast sent"),
                    Err(_) => {
                        // No current subscribers — Nostromo may be closed. Keep
                        // polling so the data is ready when a client reconnects.
                        tracing::debug!("MotherJobs broadcast: no receivers, continuing");
                    }
                }
            }
            Err(e) => {
                let unavailable = matches!(
                    e.downcast_ref::<mother::MotherCliError>(),
                    Some(mother::MotherCliError::MotherUnavailable)
                );
                if unavailable {
                    if !mother_unavailable {
                        tracing::warn!(
                            "mother CLI not found on PATH; Mother polling backs off to every {} s",
                            MOTHER_UNAVAILABLE_INTERVAL.as_secs()
                        );
                        mother_unavailable = true;
                        interval = mother_poll_interval(true);
                    }
                } else {
                    tracing::warn!("mother list_jobs error: {e:#}");
                }
                jobs_feed.publish_failure_at(ticket, format!("{e:#}"));
            }
        }
    }
}

// ── peek poller ───────────────────────────────────────────────────────────────

/// Polls `mother peek` every 3 seconds for each active (running / awaiting) job
/// and broadcasts `ServerMsg::MotherPeek` snapshots.
///
/// When a job transitions out of active state a final `MotherPeek` with empty
/// todos / tool_trail / last_text is broadcast so clients can clear the display.
async fn run_peek_poller(
    tx: broadcast::Sender<ServerMsg>,
    jobs_rx: tokio::sync::watch::Receiver<Vec<nostromo::mother::MotherJob>>,
    sensitive: nostromo::ipc::peer::SensitiveTags,
) {
    let mut active: HashSet<String> = HashSet::new();

    let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(3));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        interval.tick().await;

        // Snapshot the current job list.
        let jobs = jobs_rx.borrow().clone();
        // The list can come from a mutator's refresh, which does not register
        // work-derived jobs: do it before any peek for them is broadcast.
        sensitive.note_jobs(&jobs);

        let currently_active: HashSet<String> = jobs
            .iter()
            .filter(|j| j.state == "running" || j.state == "awaiting")
            .map(|j| j.id.clone())
            .collect();

        // Send a terminal-clear for jobs that just left the active set.
        for id in active.difference(&currently_active) {
            let _ = tx.send(ServerMsg::MotherPeek {
                job_id: id.clone(),
                todos: vec![],
                tool_trail: vec![],
                last_text: String::new(),
            });
        }

        active = currently_active;

        // Peek each active job and broadcast its snapshot.
        for id in &active {
            match mother::peek(id).await {
                Ok(snap) => {
                    let _ = tx.send(ServerMsg::MotherPeek {
                        job_id: id.clone(),
                        todos: snap.todos,
                        tool_trail: snap.tool_trail,
                        last_text: snap.last_text.chars().take(200).collect(),
                    });
                }
                Err(e) => {
                    tracing::debug!(job_id = %id, "peek error: {e:#}");
                }
            }
        }
    }
}

/// The repos a Perri decision's PR is marked `protected` for on this Mac: a
/// satellite's uplink PHI list, else the push table's (the built-in list after
/// `phi_repos_exempt`).
fn perri_decisions_phi_repos(config: &nostromo::config::Config) -> Vec<String> {
    if matches!(
        config.resolved_mode(),
        nostromo::config::DaemonMode::Satellite
    ) {
        if let Ok(setup) = config.satellite_setup_unchecked() {
            return setup.phi_repos;
        }
    }
    config
        .push
        .as_ref()
        .map(nostromo::config::PushConfig::resolved_phi_repos)
        .unwrap_or_else(|| nostromo::config::PushConfig::default().resolved_phi_repos())
}

// ── perri broadcaster ─────────────────────────────────────────────────────────

/// Every focus a `PerriState` frame could be addressed to — the lock-taking
/// half of [`nostromo::ipc::perri_state::perri_state_tags`], which owns the
/// selection rule (pinned ∪ registered, with the builtin-`perri` floor).
fn perri_state_tags(session_mgr: &Arc<Mutex<SessionManager>>, prs: &PrSnapshots) -> Vec<String> {
    // `.unwrap()`, like every other `session_mgr` access in this file and in
    // `server.rs`. The `if let Ok(..)` this replaces silently degraded to
    // "only the focuses that hold a PR" on a poisoned mutex — defeating the
    // purpose of addressing every known focus, and leaving every PR-less
    // focus rendering its last state with nothing logged to say why.
    let focus_tags: Vec<String> = session_mgr
        .lock()
        .unwrap()
        .focus_registry()
        .into_iter()
        .map(|f| f.tag)
        .collect();
    nostromo::ipc::perri_state::perri_state_tags(focus_tags, prs)
}

/// The real sources and broadcasters, started by `nostromo::agents::wire_agents`
/// for enabled agents only.
struct RealAgentSpawner {
    config: Config,
    session_mgr: Arc<Mutex<SessionManager>>,
    broadcast_tx: broadcast::Sender<ServerMsg>,
    republish_rx: tokio::sync::watch::Receiver<u64>,
    /// The daemon's per-machine state root (beside the socket).
    state_root: std::path::PathBuf,
    huey_config: nostromo::huey::HueyConfig,
    jobs_feed: nostromo::mother::JobsFeed,
    /// Set by `start_fred`, for Fred's broadcaster.
    fred_consent_rx: Option<FredConsentRx>,
    /// Set by `start_fred`, for Fred's broadcaster.
    fred_archive_rx: Option<FredArchiveRx>,
}

impl RealAgentSpawner {
    /// Slack for Fred: the source runs only on a Mac that may hold it (the
    /// whole of Slack's content stays on that Mac); every other host installs
    /// a service that says why, from its own config alone.
    fn start_slack(&self) {
        use nostromo::data::slack::{
            client::{SlackClient, SlackOptions},
            service::{install_slack_service, LiveSettings, SlackService},
            source::{ClientFactory, SlackConfig, SlackSource},
            wire::SlackHosting,
        };
        let (host, warnings) = self.config.resolve_slack_host();
        for w in &warnings {
            tracing::warn!("{w}");
        }
        let local = nostromo::push::local_host_label(self.config.host_name.as_deref());
        let hosting = if !cfg!(target_os = "macos") {
            SlackHosting::Unsupported
        } else {
            match host {
                Some(h) if h != local => SlackHosting::Elsewhere(h),
                _ => SlackHosting::Here,
            }
        };
        let store: Arc<dyn nostromo::data::slack::credentials::SlackCredentialStore> =
            Arc::from(nostromo::data::slack::default_store());
        let factory: ClientFactory =
            Arc::new(|creds| SlackClient::new(SlackOptions::default(), creds));
        let handle = (hosting == SlackHosting::Here).then(|| {
            let mut cfg = SlackConfig::new(nostromo::data::slack::limiter::Clock::system());
            cfg.state_path = dirs_next::home_dir()
                .map(|h| h.join(".nostromo").join("fred").join("slack-local.json"));
            cfg.wake = Some(fred_wake::subscribe());
            SlackSource::spawn(Arc::clone(&store), Arc::clone(&factory), cfg)
        });
        nostromo::data::fred_refresh::install_slack(handle.as_ref().map(|h| h.cmd.clone()));
        // The live channel (Socket Mode) belongs to the service: started here
        // when signed in with an app token, restarted on a sign-in, stopped on
        // a sign-out, and never outliving the source.
        let here = handle.is_some();
        let live = here.then(|| {
            LiveSettings::new(
                nostromo::data::slack::limiter::Clock::system(),
                Some(fred_wake::subscribe()),
            )
        });
        let service = SlackService::with_live(hosting, store, factory, handle, live);
        install_slack_service(Some(service.clone()));
        if here {
            tokio::spawn(async move { service.restart_live().await });
        }
    }
}

impl nostromo::agents::AgentSpawner for RealAgentSpawner {
    fn start_huey(&mut self) -> nostromo::agents::HueySources {
        let mut deps = nostromo::huey::HueyDeps::production(
            self.state_root.clone(),
            self.huey_config.clone(),
            self.config.code_root_dir(),
            std::sync::Arc::new(nostromo::huey::run::DaemonLive {
                jobs: self.jobs_feed.clone(),
            }),
        );
        // Normal and tight runs curate in a hidden, restricted session.
        deps.curator = std::sync::Arc::new(nostromo::huey::SessionCurator::new(
            std::sync::Arc::new(nostromo::data::work::picks::SessionManagerHost::new(
                Arc::clone(&self.session_mgr),
            )),
            deps.bridge.clone(),
        ));
        nostromo::huey::HueyEngine::spawn(deps)
    }

    fn start_perri(&mut self) -> nostromo::agents::PerriSources {
        // The manual states (defer, ignore, hold): their store and audit live
        // beside the queue revision, on this Mac's clock and zone. The Mac
        // app's verbs reach them through the handle.
        // Where they live depends on the uplink: a primary (or a daemon with
        // none) keeps them, a personal satellite mirrors the primary's, and a
        // work satellite has none (`docs/perri-queue.md`, "Several Macs").
        let mode = nostromo::data::perri_curation::StoreMode::for_daemon(
            match self.config.resolved_mode() {
                nostromo::config::DaemonMode::Satellite => Some(
                    self.config
                        .uplink
                        .as_ref()
                        .map_or_else(nostromo::ipc::devices::Egress::default, |u| u.egress),
                ),
                nostromo::config::DaemonMode::Primary => None,
            },
        );
        info!(mode = ?mode, "perri queue manual states");
        let manual = nostromo::data::perri_curation::handle::ManualStates::for_mode(
            mode,
            &self.state_root,
            Arc::new(nostromo::data::perri_curation::clock::SystemClock::new()),
        );
        let (queue_handle, queue_commands) =
            nostromo::data::perri_curation::handle::HiddenStoreHandle::channel_for(
                &nostromo::push::local_host_label(self.config.host_name.as_deref()),
                mode,
            );
        self.session_mgr
            .lock()
            .unwrap()
            .configure_perri_queue_handle(queue_handle);
        // Perri's review decisions go stale with the queue's actionable rows.
        let decisions = self
            .session_mgr
            .lock()
            .unwrap()
            .perri_decisions()
            .map(|engine| Arc::clone(engine.store()));
        let (queue_rx, queue_refresh_tx, queue_relay_tx) = PerriQueueNativeSource::spawn_observed(
            self.config.clone(),
            Some(self.state_root.clone()),
            manual,
            queue_commands,
            decisions,
        );
        // W7 — D8 backstop. The PR source serves a pin only while its focus still
        // exists, so a missed eviction cannot resurrect one. `None` until a client
        // has actually pushed a registry: an empty registry means "nobody has told
        // us yet", and treating it as "no focus exists" would blank every focus's
        // PR for the window between daemon start and the first push.
        let live_focuses: nostromo::data::perri_pr_native::LiveFocuses = {
            let session_mgr = Arc::clone(&self.session_mgr);
            Arc::new(move || session_mgr.lock().unwrap().live_focus_tags())
        };
        let (pr_rx, pr_refresh_tx) =
            PerriPrNativeSource::spawn(self.config.clone(), Some(live_focuses));

        // The Jira site is resolved once here (it reads a file) and rides on
        // every `PerriState` frame, for the Mac's host allowlist.
        let jira_site =
            nostromo::data::work::credentials::JiraSite::from_config(&self.config).lookup();

        // f1: attach-replay for `ServerMsg::PerriState` (see `PerriStateProvider`).
        // Registered here, not inside the `write_bridge_mcp_config()` success arm:
        // Perri replay has nothing to do with the MCP bridge.
        self.session_mgr
            .lock()
            .unwrap()
            .configure_perri_state_provider(Arc::new(
                WatchPerriStateProvider::new(queue_rx.clone(), pr_rx.clone())
                    .with_jira_site(jira_site.clone()),
            ));
        nostromo::agents::PerriSources {
            queue_rx,
            queue_refresh_tx,
            queue_relay_tx,
            pr_rx,
            pr_refresh_tx,
        }
    }

    fn start_fred(&mut self) -> (nostromo::agents::MailboxRx, nostromo::agents::CalendarRx) {
        // The IPC `WorkRefresh { fred: true }` wakes the sources through the
        // same dirty files they already watch.
        nostromo::data::fred_refresh::install(self.config.fred_state_dir());
        // A wake (the Mac slept) marks both sources "catching up" and reads
        // them at once.
        fred_wake::start();
        self.start_slack();
        self.fred_consent_rx = Some(start_fred_write_consent(self.config.clone()));
        // In both account modes (it refuses requests itself without a
        // Microsoft account), and before the mailbox source that reads its
        // overlay.
        let archive = fred_archive::install(ArchiveDeps {
            config: self.config.clone(),
            client: None,
            tokens: Arc::new(InstalledWriteConsent),
            overlay: ArchiveOverlay::shared(),
            statusline: StatuslineRefresher::default(),
            activity_log: nostromo::model::activity::activity_path(),
            timing: ArchiveTiming::default(),
        });
        self.fred_archive_rx = Some(archive.subscribe());
        let (accounts, warnings) = self.config.resolve_fred_accounts();
        for w in &warnings {
            tracing::warn!("{w}");
        }
        match accounts {
            nostromo::config::FredAccounts::Legacy => (
                FredMailboxNativeSource::spawn(self.config.clone()),
                FredCalendarNativeSource::spawn(self.config.clone()),
            ),
            nostromo::config::FredAccounts::Configured(_) => {
                nostromo::data::fred_accounts::spawn(&self.config)
            }
        }
    }

    fn start_teri(&mut self) -> nostromo::agents::TeriSources {
        let todos_refresh = Arc::new(tokio::sync::Notify::new());
        let todos_rx = TeriTodosNativeSource::spawn_with_refresh(Arc::clone(&todos_refresh));

        // The work hub merges every Teri work source (todos now; repo docs, Jira
        // and Sentry as they land), broadcasts changes and answers `WorkService`
        // requests from the Mac. It is built after the Teri source and before the
        // MCP state so the MCP tools read the same hub.
        let work_hub =
            nostromo::data::work::hub::WorkHub::spawn(nostromo::data::work::hub::HubDeps {
                broadcast_tx: self.broadcast_tx.clone(),
                todos_rx: todos_rx.clone(),
                session_mgr: Some(Arc::clone(&self.session_mgr)),
                republish_rx: Some(self.republish_rx.clone()),
                jira_site: nostromo::data::work::credentials::JiraSite::from_config(&self.config),
                todos_refresh: Some(todos_refresh),
                jira: Some(Arc::new(
                    nostromo::data::work::jira::JiraWorkSource::from_config(&self.config),
                )),
                sentry: Some(nostromo::data::work::sentry::SentryConfig::from_environment()),
                repo_docs_root: Some(self.config.code_root_dir()),
                picks_path: Some(nostromo::data::work::picks::default_path()),
                picks_host: None,
                picks_timeout: None,
            });
        // The Stand-up tab's reports (`~/.claude/standup-reports/`, written only
        // by the Teri skill). Day facts are a stub that answers "unknown".
        nostromo::data::standup::install_standup_service(nostromo::data::standup::spawn(
            nostromo::data::standup::StandupDeps {
                dir: dirs_next::home_dir()
                    .unwrap_or_else(|| std::path::PathBuf::from("/tmp"))
                    .join(".claude")
                    .join("standup-reports"),
                broadcast_tx: self.broadcast_tx.clone(),
                republish_rx: Some(self.republish_rx.clone()),
                jira_site: nostromo::data::work::credentials::JiraSite::from_config(&self.config),
                facts: Arc::new(nostromo::data::standup::day_facts::UnknownDayFacts),
                clock: Arc::new(nostromo::data::authored_prs::SystemClock),
                debounce: None,
            },
        ));
        nostromo::agents::TeriSources {
            todos_rx,
            work_hub: Some(work_hub),
        }
    }

    fn start_perri_broadcaster(
        &mut self,
        queue_rx: nostromo::agents::PerriQueueRx,
        pr_rx: nostromo::agents::PerriPrRx,
    ) {
        tokio::spawn(run_perri_broadcaster(
            self.broadcast_tx.clone(),
            Arc::clone(&self.session_mgr),
            queue_rx,
            pr_rx,
            nostromo::data::work::credentials::JiraSite::from_config(&self.config).lookup(),
        ));
    }

    fn start_fred_broadcaster(
        &mut self,
        mailbox_rx: nostromo::agents::MailboxRx,
        calendar_rx: nostromo::agents::CalendarRx,
    ) {
        let slack = nostromo::data::slack::service::slack_service().map(|svc| SlackFeed {
            rx: svc.view_rx(),
            hosting: svc.hosting().clone(),
        });
        tokio::spawn(run_fred_broadcaster(
            self.broadcast_tx.clone(),
            mailbox_rx,
            calendar_rx,
            slack,
            self.fred_consent_rx.clone(),
            self.fred_archive_rx.clone(),
            self.republish_rx.clone(),
            fred_wake::subscribe(),
            Freshness::daemon(),
            fred_needs_you::daemon_wake_flags(),
        ));
    }

    fn start_teri_broadcaster(&mut self, todos_rx: nostromo::agents::TodosRx) {
        tokio::spawn(run_teri_broadcaster(
            todos_rx,
            self.broadcast_tx.clone(),
            self.republish_rx.clone(),
        ));
    }
}

/// Watch the Perri native sources and broadcast `PerriState` per focus (W7 — D7).
///
/// Sends one initial broadcast immediately (so clients that connect after the
/// first fetch still see current state), then loops on `tokio::select!` over
/// both channels.
///
/// A queue change re-sends every focus — the queue is fleet-wide (D9). A PR
/// change re-sends only the focuses whose PR actually moved, because with N
/// focuses pinned, one pickup otherwise puts N copies of a possibly-500 KB
/// snapshot on the wire.
async fn run_perri_broadcaster(
    tx: broadcast::Sender<ServerMsg>,
    session_mgr: Arc<Mutex<SessionManager>>,
    mut queue_rx: tokio::sync::watch::Receiver<Option<PrQueueSnapshot>>,
    mut pr_rx: tokio::sync::watch::Receiver<PrSnapshots>,
    jira_site: Option<String>,
) {
    let broadcast = |tx: &broadcast::Sender<ServerMsg>,
                     tags: &[String],
                     queue: Option<&PrQueueSnapshot>,
                     prs: &PrSnapshots| {
        for tag in tags {
            let _ = tx.send(build_perri_state(
                tag,
                queue,
                prs.get(tag).map(|s| &**s),
                jira_site.as_deref(),
            ));
        }
    };

    let mut previous: PrSnapshots = pr_rx.borrow().clone();

    // Initial broadcast — borrow briefly, clone data, drop borrow before send.
    {
        let queue = queue_rx.borrow().clone();
        let tags = perri_state_tags(&session_mgr, &previous);
        broadcast(&tx, &tags, queue.as_ref(), &previous);
    }

    loop {
        tokio::select! {
            result = queue_rx.changed() => {
                if result.is_err() { break; } // sender dropped — clean exit
                let queue = queue_rx.borrow_and_update().clone();
                let prs   = pr_rx.borrow().clone();
                let tags  = perri_state_tags(&session_mgr, &prs);
                broadcast(&tx, &tags, queue.as_ref(), &prs);
            }
            result = pr_rx.changed() => {
                if result.is_err() { break; }
                let queue = queue_rx.borrow().clone();
                let prs   = pr_rx.borrow_and_update().clone();
                let changed: Vec<String> = {
                    let mut v: Vec<String> =
                        nostromo::data::perri_pr::changed_tags(&previous, &prs)
                            .into_iter()
                            .collect();
                    v.sort();
                    v
                };
                previous = prs.clone();
                broadcast(&tx, &changed, queue.as_ref(), &prs);
            }
        }
    }

    tracing::debug!("perri broadcaster exiting — watch channels closed");
}

// ── Fred broadcaster ─────────────────────────────────────────────────────────

/// Slack's view and where this host stands on holding it, for the broadcaster.
struct SlackFeed {
    rx: tokio::sync::watch::Receiver<nostromo::data::slack::source::SlackView>,
    hosting: nostromo::data::slack::wire::SlackHosting,
}

/// Where Fred's permission to archive stands; `None` until the service is built.
type FredConsentRx = tokio::sync::watch::Receiver<Option<FredArchiveConsentState>>;

/// Which messages are pending, archived or moving back.
type FredArchiveRx = tokio::sync::watch::Receiver<Vec<FredArchiveRow>>;

/// Build and install the write-consent service on a task of its own, so the
/// mail and calendar sources never wait for it, and relay its state.
fn start_fred_write_consent(config: Config) -> FredConsentRx {
    let (tx, rx) = tokio::sync::watch::channel(None);
    tokio::spawn(async move {
        let service = Arc::new(FredWriteConsent::new(&config).await);
        let mut state = service.subscribe();
        install_fred_write_consent(service);
        loop {
            tx.send_replace(Some(state.borrow_and_update().clone()));
            if state.changed().await.is_err() {
                break;
            }
        }
    });
    rx
}

/// How often `FredState` is re-sent with nothing new from a source: rows age
/// out (a meeting passes its 10-minute mark) and freshness windows lapse.
const FRED_REBROADCAST: std::time::Duration = std::time::Duration::from_secs(30);

/// Sends a frame unless it is byte for byte the one it sent last. `ServerMsg`
/// has no `PartialEq`, so the serialized bytes are what is compared.
#[derive(Default)]
struct LastFrame(Option<Vec<u8>>);

impl LastFrame {
    /// `forced` sends an identical frame too.
    fn send(&mut self, tx: &broadcast::Sender<ServerMsg>, frame: ServerMsg, forced: bool) {
        // A frame that cannot be serialized is never taken for a repeat.
        let bytes = serde_json::to_vec(&frame).ok();
        if !forced && bytes.is_some() && bytes == self.0 {
            return;
        }
        self.0 = bytes;
        let _ = tx.send(frame);
    }
}

/// Broadcast `FredState` (and `slack_state`) when they change.
///
/// A source that notifies without changing anything sends nothing: a spinning
/// source must not flood the clients. These turns are **forced**, and send
/// even an identical frame: the first one, a wake, every [`FRED_REBROADCAST`]
/// (`FredState` only), and a change of `republish_rx` (the retained-frame cache
/// lagged and was cleared, so it must be refilled now).
///
/// Skipping starves no new client: one that connects is replayed the server's
/// retained frames, not a send from here, and a skipped frame is identical to
/// the retained one. When that cache is cleared, the republish refills it.
///
/// No field is stamped when the frame is built (the times in it are the
/// sources' own read times), so an unchanged state compares equal.
///
/// After a wake a source reports `catching_up` until it next publishes.
#[allow(clippy::too_many_arguments)]
async fn run_fred_broadcaster(
    tx: broadcast::Sender<ServerMsg>,
    mut mailbox_rx: tokio::sync::watch::Receiver<Option<MailboxSnapshot>>,
    mut calendar_rx: tokio::sync::watch::Receiver<Option<CalendarSnapshot>>,
    mut slack: Option<SlackFeed>,
    mut consent: Option<FredConsentRx>,
    mut archive: Option<FredArchiveRx>,
    mut republish_rx: tokio::sync::watch::Receiver<u64>,
    mut wake_rx: tokio::sync::watch::Receiver<u64>,
    windows: Freshness,
    shared_waking: fred_needs_you::SharedWakeFlags,
) {
    let mut waking = WakeFlags::default();
    let mut tick = tokio::time::interval_at(
        tokio::time::Instant::now() + FRED_REBROADCAST,
        FRED_REBROADCAST,
    );
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The first frame is sent at once, so a client that connects after the
    // first fetch still gets state.
    // `slack_state` is sent at the start, on a Slack change, a republish and a
    // wake; not on the 30 s tick (nothing in it ages).
    let mut slack_due = true;
    let mut forced = true;
    let mut last_fred = LastFrame::default();
    let mut last_slack = LastFrame::default();
    // The Slack view's sender is gone (the source stopped): keep its last view,
    // stop waiting for changes.
    let mut slack_live = slack.is_some();
    // Likewise for the consent state.
    let mut consent_live = consent.is_some();
    // And for the archive state.
    let mut archive_live = archive.is_some();
    loop {
        *shared_waking.lock().unwrap_or_else(|e| e.into_inner()) = waking;
        let slack_input = slack.as_ref().map(|f| {
            let view = f.rx.borrow();
            nostromo::data::slack::wire::needs_you_input(&view, &f.hosting)
        });
        let fred = build_fred_state(
            &mailbox_rx,
            &calendar_rx,
            consent.as_ref(),
            archive.as_ref(),
            slack_input.as_ref(),
            &waking,
            &windows,
            chrono::Utc::now(),
        );
        last_fred.send(&tx, fred, forced);
        if let (true, Some(f)) = (slack_due, slack.as_ref()) {
            let body = nostromo::data::slack::wire::state_body(&f.rx.borrow(), &f.hosting);
            let frame = nostromo::ipc::slack_verbs::state_frame(body);
            last_slack.send(&tx, frame, forced);
        }
        slack_due = false;
        forced = false;
        tokio::select! {
            r = async {
                match slack.as_mut() {
                    Some(f) if slack_live => f.rx.changed().await,
                    _ => std::future::pending().await,
                }
            } => {
                slack_live = r.is_ok();
                slack_due = true;
            }
            r = async {
                match consent.as_mut() {
                    Some(rx) if consent_live => rx.changed().await,
                    _ => std::future::pending().await,
                }
            } => consent_live = r.is_ok(),
            r = async {
                match archive.as_mut() {
                    Some(rx) if archive_live => rx.changed().await,
                    _ => std::future::pending().await,
                }
            } => archive_live = r.is_ok(),
            r = mailbox_rx.changed() => {
                if r.is_err() { break; }
                waking.mail = false;
            }
            r = calendar_rx.changed() => {
                if r.is_err() { break; }
                waking.calendar = false;
            }
            // The server (the sender) going away means the daemon is shutting down.
            r = republish_rx.changed() => {
                if r.is_err() { break; }
                slack_due = true;
                forced = true;
            }
            r = wake_rx.changed() => {
                if r.is_err() { break; }
                waking = WakeFlags::all();
                slack_due = true;
                forced = true;
            }
            _ = tick.tick() => forced = true,
        }
    }
}

/// Build a `FredState` from the current watch contents, substituting
/// `default()` snapshots when a source has not produced data yet. The Needs-you
/// list and the per-source states are computed from the same snapshots.
#[allow(clippy::too_many_arguments)]
fn build_fred_state(
    mailbox_rx: &tokio::sync::watch::Receiver<Option<MailboxSnapshot>>,
    calendar_rx: &tokio::sync::watch::Receiver<Option<CalendarSnapshot>>,
    consent: Option<&FredConsentRx>,
    archive: Option<&FredArchiveRx>,
    slack: Option<&nostromo::data::fred_needs_you::SlackInput>,
    waking: &WakeFlags,
    windows: &Freshness,
    now: chrono::DateTime<chrono::Utc>,
) -> ServerMsg {
    let mailbox = mailbox_rx.borrow().clone();
    let calendar = calendar_rx.borrow().clone();
    let (needs_you, sources) = fred_needs_you::needs_you_with_slack(
        &SourceInputs {
            mailbox: mailbox.as_ref(),
            calendar: calendar.as_ref(),
        },
        slack,
        now,
        waking,
        windows,
    );
    // Set after Needs you is computed, so consent never changes it.
    let mut mailbox = mailbox.unwrap_or_default();
    mailbox.archive = consent.and_then(|rx| rx.borrow().clone());
    let mut frame = ServerMsg::fred_state(
        mailbox,
        calendar.unwrap_or_default(),
        Some(needs_you),
        sources,
    );
    if let (ServerMsg::FredState { archive: rows, .. }, Some(rx)) = (&mut frame, archive) {
        rows.clone_from(&rx.borrow());
    }
    frame
}

// ── teri broadcaster ──────────────────────────────────────────────────────────

/// Watch the `TeriTodosNativeSource` channel and broadcast a `TeriState` frame
/// whenever the snapshot changes.  The first emission covers the initial poll.
///
/// A change of `republish_rx` (the retained-frame cache lagged) re-emits the
/// current value at once.
async fn run_teri_broadcaster(
    mut rx: tokio::sync::watch::Receiver<Option<nostromo::data::teri_todos::TeriTodosSnapshot>>,
    tx: broadcast::Sender<ServerMsg>,
    mut republish_rx: tokio::sync::watch::Receiver<u64>,
) {
    loop {
        // Emit the current value first (covers the initial snapshot), then wait
        // for the next change before emitting again.
        if let Some(snap) = rx.borrow_and_update().clone() {
            // Bodies are bounded for the wire; the hub reads the full ones from `rx`.
            let _ = tx.send(ServerMsg::TeriState {
                todos: snap.for_wire(),
            });
        }
        tokio::select! {
            r = rx.changed() => {
                if r.is_err() {
                    break; // sender dropped — daemon shutting down
                }
            }
            r = republish_rx.changed() => { if r.is_err() { break; } }
        }
    }
}

// ── helpers ───────────────────────────────────────────────────────────────────

/// Delete log files in `dir` whose modification time is older than `keep_days` days.
/// Silent on any I/O error — log pruning is best-effort.
fn prune_old_logs(dir: &std::path::Path, keep_days: u64) {
    let cutoff = std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(keep_days * 86_400))
        .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    if let Ok(modified) = meta.modified() {
                        if modified < cutoff {
                            let _ = std::fs::remove_file(entry.path());
                        }
                    }
                }
            }
        }
    }
}

fn daemon_log_dir() -> PathBuf {
    dirs_next::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".cache")
        .join("nostromd")
        .join("log")
}

/// Start the author's PR list: its engine, the demand board the session
/// manager routes the Mac's verbs to, and the task that broadcasts each
/// snapshot on the local-only `authored_prs` topic.
#[allow(clippy::too_many_arguments)]
fn start_authored_prs(
    config: &nostromo::config::Config,
    relay_rx: tokio::sync::mpsc::UnboundedReceiver<nostromo::data::relay_client::QueueSignal>,
    relay_status: Arc<nostromo::data::relay_client::RelayStatus>,
    jobs_rx: tokio::sync::watch::Receiver<Vec<nostromo::mother::MotherJob>>,
    session_mgr: &Arc<std::sync::Mutex<nostromo::ipc::session_manager::SessionManager>>,
    broadcast_tx: tokio::sync::broadcast::Sender<ServerMsg>,
    mut republish: tokio::sync::watch::Receiver<u64>,
    state_root: std::path::PathBuf,
    notice_engine: &Arc<nostromo::mother::notices::NoticeEngine>,
    joins: Option<nostromo::data::authored_prs::auto_tell::JoinsLookup>,
) -> nostromo::ipc::changes_device::ChangesSource {
    use nostromo::data::authored_prs::{AuthoredPrsSource, Deps, FocusInfo};
    let exclude_orgs = nostromo::data::authored_prs::exclude::ExcludedOrgs::from_config(config);
    let github =
        match nostromo::data::github_client::GithubClient::new(config.github_token_path.as_deref())
        {
            Ok(c) => Some(c),
            Err(_) => {
                tracing::warn!(
                    "authored-prs: no GitHub token; the list stays off (token: missing)"
                );
                None
            }
        };
    let focuses: nostromo::data::authored_prs::FocusProvider = {
        let mgr = Arc::clone(session_mgr);
        Arc::new(move || {
            let mgr = mgr.lock().unwrap();
            mgr.focus_registry()
                .into_iter()
                .map(|f| FocusInfo {
                    session_id: mgr.current_session_id(&f.tag),
                    spawn_cwd: mgr.cwd_for(&f.tag),
                    project_path: f.project_path.as_ref().map(std::path::PathBuf::from),
                    name: f.display_name,
                    agent_name: f.agent_name,
                    built_in: f.is_built_in,
                    tag: f.tag,
                })
                .collect()
        })
    };
    let projects_root = dirs_next::home_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp"))
        .join(".claude")
        .join("projects");
    let handle = AuthoredPrsSource::spawn(Deps {
        api_base: nostromo::data::github_client::GITHUB_API_BASE.to_string(),
        github,
        token_resolver: Some({
            let path = config.github_token_path.clone();
            Arc::new(move || nostromo::data::github_client::GithubClient::new(path.as_deref()).ok())
        }),
        relay_status,
        relay_configured: config.relay_url.is_some() && config.relay_token.is_some(),
        relay_rx: Some(relay_rx),
        jobs_rx,
        focuses,
        projects_root: projects_root.clone(),
        clock: authored_prs_clock(),
        state_root: Some(state_root),
        exclude_orgs,
        ready_notice: config.authored_prs_auto_tell,
    });
    {
        let mut mgr = session_mgr.lock().unwrap();
        mgr.configure_authored_prs(Arc::clone(&handle.demand));
        let actions = Arc::new(nostromo::data::authored_prs::AuthoredPrActions::new(
            &handle,
            projects_root,
            dirs_next::home_dir()
                .unwrap_or_else(|| std::path::PathBuf::from("/tmp"))
                .join(".claude")
                .join("agents"),
            authored_prs_clock(),
        ));
        mgr.configure_authored_pr_actions(Arc::clone(&actions));
        // Off unless `authored_prs_auto_tell = true`: tell the owner of a PR
        // that it needs attention, without a click, and (with the notice
        // engine's PR routing, set from the same flag) tell it the relay's
        // reviews, pushes and finished checks on a PR it opened itself.
        if config.authored_prs_auto_tell {
            nostromo::data::authored_prs::auto_tell::spawn(
                Arc::clone(notice_engine),
                actions,
                handle.snapshot.clone(),
                joins,
            );
        }
    }
    let changes_source = nostromo::ipc::changes_device::ChangesSource::of(&handle);
    let mut snapshot_rx = handle.snapshot;
    tokio::spawn(async move {
        let _keep_alive = handle.task;
        loop {
            let latest = snapshot_rx.borrow_and_update().clone();
            if let Some(snapshot) = latest {
                let _ = broadcast_tx.send(ServerMsg::AuthoredPrs { snapshot });
            }
            tokio::select! {
                changed = snapshot_rx.changed() => {
                    if changed.is_err() { return; }
                }
                // The retained cache lagged: send the current snapshot again.
                changed = republish.changed() => {
                    if changed.is_err() { return; }
                }
            }
        }
    });
    changes_source
}

/// What a ready notice says of a PR's joins, answered from `host`'s memory.
fn joins_lookup(
    host: Arc<nostromo::lambert_host::LambertHost>,
) -> nostromo::data::authored_prs::auto_tell::JoinsLookup {
    Arc::new(move |url: &str, head: &str| host.joins_of(url, head))
}

/// The wall clock the authored-PR daemon runs on: the real one, which keeps up
/// when the Mac sleeps. (`TokioClock` is for tests: it stops while asleep.)
fn authored_prs_clock() -> Arc<dyn nostromo::data::authored_prs::Clock> {
    Arc::new(nostromo::data::authored_prs::SystemClock)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostromo::data::fred_write_consent::FredArchiveConsentStatus;
    use nostromo::ipc::fred_archive_verbs::{FredArchiveRow, FredArchiveState};
    use std::time::Duration;
    use tokio::sync::watch;

    #[tokio::test(start_paused = true)]
    async fn the_authored_pr_clock_is_the_real_wall_clock_not_tokios_paused_one() {
        let clock = authored_prs_clock();
        let before = clock.now();
        // A tokio-driven clock would jump an hour; the wall clock does not move.
        tokio::time::advance(Duration::from_secs(3600)).await;
        let moved = clock.now() - before;
        assert!(
            moved < chrono::Duration::seconds(60),
            "the clock followed tokio's time: moved {moved}"
        );
        let off = (clock.now() - chrono::Utc::now()).num_seconds().abs();
        assert!(off < 60, "not the wall clock: {off}s off");
    }

    async fn ticks_within(interval: &mut tokio::time::Interval, d: Duration) -> bool {
        tokio::time::advance(d).await;
        tokio::time::timeout(Duration::ZERO, interval.tick())
            .await
            .is_ok()
    }

    #[tokio::test(start_paused = true)]
    async fn mother_polls_every_2s_backs_off_to_60s_and_resets_to_2s() {
        let mut normal = mother_poll_interval(false);
        normal.tick().await; // first tick is immediate
        assert!(!ticks_within(&mut normal, Duration::from_millis(1900)).await);
        assert!(ticks_within(&mut normal, Duration::from_millis(100)).await);

        let mut backoff = mother_poll_interval(true);
        assert!(!ticks_within(&mut backoff, Duration::from_secs(59)).await);
        assert!(ticks_within(&mut backoff, Duration::from_secs(1)).await);
        // Not due again after only 2 s.
        assert!(!ticks_within(&mut backoff, Duration::from_secs(2)).await);

        // Mother returns: back to the 2 s cadence.
        let mut reset = mother_poll_interval(false);
        reset.tick().await;
        assert!(ticks_within(&mut reset, Duration::from_secs(2)).await);
    }

    async fn next_frame(rx: &mut broadcast::Receiver<ServerMsg>) -> ServerMsg {
        tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("a frame within 2s")
            .expect("channel open")
    }

    async fn nothing_for_a_moment(rx: &mut broadcast::Receiver<ServerMsg>) {
        assert!(
            tokio::time::timeout(Duration::from_millis(150), rx.recv())
                .await
                .is_err(),
            "no frame was expected"
        );
    }

    /// A broadcaster with a Slack feed that does not run Slack here: Fred's
    /// state lists a `slack` source that says why, and `slack_state` is sent once
    /// at the start and again only on a Slack change, never on the quiet tick.
    #[tokio::test]
    async fn the_fred_broadcaster_says_slack_is_elsewhere_from_this_hosts_own_config() {
        use nostromo::data::fred_needs_you::{FredSourceKind, FredSourceState, FredStateReason};
        use nostromo::data::slack::wire::SlackHosting;
        let (tx, mut rx) = broadcast::channel(16);
        let (_mailbox_tx, mailbox_rx) = watch::channel(None::<MailboxSnapshot>);
        let (_calendar_tx, calendar_rx) = watch::channel(None::<CalendarSnapshot>);
        let (_republish_tx, republish_rx) = watch::channel(0u64);
        let (_wake_tx, wake_rx) = watch::channel(0u64);
        // The view of a host that does not run the source: its status is the
        // default "not set up", and the hosting decides what the frames say.
        let svc = nostromo::data::slack::service::SlackService::new(
            SlackHosting::Elsewhere("kobe".into()),
            Arc::new(nostromo::data::slack::credentials::MemoryStore::new()),
            Arc::new(|creds| {
                nostromo::data::slack::client::SlackClient::new(
                    nostromo::data::slack::client::SlackOptions::default(),
                    creds,
                )
            }),
            None,
        );
        let feed = SlackFeed {
            rx: svc.view_rx(),
            hosting: svc.hosting().clone(),
        };
        tokio::spawn(run_fred_broadcaster(
            tx,
            mailbox_rx,
            calendar_rx,
            Some(feed),
            None,
            None,
            republish_rx,
            wake_rx,
            Freshness::default(),
            Default::default(),
        ));

        let ServerMsg::FredState {
            sources, needs_you, ..
        } = next_frame(&mut rx).await
        else {
            panic!("expected FredState first");
        };
        let slack = sources
            .iter()
            .find(|s| s.source == FredSourceKind::Slack)
            .expect("a slack source entry");
        assert_eq!(slack.state, FredSourceState::NotSetUp);
        assert_eq!(slack.reason, Some(FredStateReason::Elsewhere));
        assert!(needs_you
            .unwrap()
            .rows
            .iter()
            .all(|r| !format!("{:?}", r.kind).contains("Slack")));
        match next_frame(&mut rx).await {
            ServerMsg::SlackState {
                status,
                elsewhere_host,
                conversations,
                ..
            } => {
                assert_eq!(status.reason, Some(FredStateReason::Elsewhere));
                assert_eq!(elsewhere_host.as_deref(), Some("kobe"));
                assert!(conversations.is_empty());
            }
            other => panic!("expected SlackState, got {other:?}"),
        }
        nothing_for_a_moment(&mut rx).await;
    }

    #[tokio::test]
    async fn the_fred_broadcaster_publishes_its_current_state_again_when_asked_to_republish() {
        let (tx, mut rx) = broadcast::channel(16);
        let (_mailbox_tx, mailbox_rx) = watch::channel(Some(MailboxSnapshot {
            unread_count: 3,
            ..Default::default()
        }));
        let (_calendar_tx, calendar_rx) = watch::channel(None::<CalendarSnapshot>);
        let (republish_tx, republish_rx) = watch::channel(0u64);
        let (_wake_tx, wake_rx) = watch::channel(0u64);
        tokio::spawn(run_fred_broadcaster(
            tx,
            mailbox_rx,
            calendar_rx,
            None,
            None,
            None,
            republish_rx,
            wake_rx,
            Freshness::default(),
            Default::default(),
        ));

        assert!(
            matches!(next_frame(&mut rx).await, ServerMsg::FredState { mailbox, .. } if mailbox.unread_count == 3)
        );
        nothing_for_a_moment(&mut rx).await;

        republish_tx.send_modify(|g| *g += 1);
        assert!(
            matches!(next_frame(&mut rx).await, ServerMsg::FredState { mailbox, .. } if mailbox.unread_count == 3),
            "a republish request must re-send FredState without waiting for the source"
        );
    }

    #[tokio::test]
    async fn the_mcp_state_reads_the_wake_flags_the_broadcaster_published() {
        let (tx, mut rx) = broadcast::channel(16);
        let (_mailbox_tx, mailbox_rx) = watch::channel(None::<MailboxSnapshot>);
        let (_calendar_tx, calendar_rx) = watch::channel(None::<CalendarSnapshot>);
        let (_republish_tx, republish_rx) = watch::channel(0u64);
        let (wake_tx, wake_rx) = watch::channel(0u64);
        tokio::spawn(run_fred_broadcaster(
            tx.clone(),
            mailbox_rx,
            calendar_rx,
            None,
            None,
            None,
            republish_rx,
            wake_rx,
            Freshness::daemon(),
            fred_needs_you::daemon_wake_flags(),
        ));
        // The MCP state is built the way the daemon builds it.
        let dir = tempfile::TempDir::new().unwrap();
        let backend = DaemonMcpBackend {
            pane_registry: Arc::new(Mutex::new(
                nostromo::ipc::pane_registry::PaneRegistry::with_store_path(
                    dir.path().join("panes.json"),
                ),
            )),
            session_mgr: Arc::new(Mutex::new(nostromo::ipc::SessionManager::with_store_path(
                dir.path().join("sessions.json"),
            ))),
            broadcast_tx: tx,
            perri: Default::default(),
            decisions: Default::default(),
            tickets: Default::default(),
            tracker: Default::default(),
            terminals: nostromo::terminal::TerminalAgentApi::in_memory(),
            pane_policy: Default::default(),
            visuals: Default::default(),
        };
        let state = McpSharedState::for_daemon_with_sources(
            backend,
            nostromo::mcp::DaemonSources {
                perri_queue_rx: watch::channel(None).1,
                perri_pr_rx: watch::channel(nostromo::data::perri_pr::no_prs()).1,
                mother: nostromo::mother::JobsFeed::new(),
                fred_mailbox_rx: watch::channel(None).1,
                fred_calendar_rx: watch::channel(None).1,
                teri_todos_rx: watch::channel(None).1,
                work_hub: None,
                huey: None,
                huey_rx: watch::channel(nostromo::huey::HueyView::default()).1,
                enabled_agents: nostromo::agents::EnabledAgents::all(),
            },
        );

        next_frame(&mut rx).await;
        assert_eq!(
            fred_needs_you::read_wake_flags(&state.fred_waking),
            WakeFlags::default()
        );

        wake_tx.send_modify(|g| *g += 1);
        next_frame(&mut rx).await;
        assert_eq!(
            fred_needs_you::read_wake_flags(&state.fred_waking),
            WakeFlags::all(),
            "after a wake the MCP state holds the flags the broadcaster used"
        );
    }

    // ── Fred broadcaster: Needs you, source states, wake, rebroadcast ──────────

    fn healthy_mailbox() -> MailboxSnapshot {
        let now = chrono::Utc::now();
        MailboxSnapshot {
            generated_at: Some(now),
            state: nostromo::data::work::model::SourceState::Empty,
            updated_at: Some(now),
            ..Default::default()
        }
    }

    fn healthy_calendar() -> CalendarSnapshot {
        let now = chrono::Utc::now();
        CalendarSnapshot {
            generated_at: Some(now),
            state: nostromo::data::work::model::SourceState::Empty,
            updated_at: Some(now),
            sweater: "sage".to_owned(),
            ..Default::default()
        }
    }

    struct SourceStates(
        Vec<(
            fred_needs_you::FredSourceKind,
            fred_needs_you::FredSourceState,
        )>,
    );

    impl SourceStates {
        fn get(
            &self,
            kind: &fred_needs_you::FredSourceKind,
        ) -> Option<&fred_needs_you::FredSourceState> {
            self.0.iter().find(|(k, _)| k == kind).map(|(_, s)| s)
        }
    }

    /// The Needs-you part of a `FredState` frame: the snapshot and one state per source.
    fn needs_you_of(frame: ServerMsg) -> (fred_needs_you::NeedsYouSnapshot, SourceStates) {
        let ServerMsg::FredState {
            needs_you, sources, ..
        } = frame
        else {
            panic!("expected a FredState frame");
        };
        let by_kind = SourceStates(sources.iter().map(|s| (s.source, s.state)).collect());
        (needs_you.expect("needs_you is always sent"), by_kind)
    }

    async fn let_the_broadcaster_run() {
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
    }

    struct FredRig {
        rx: broadcast::Receiver<ServerMsg>,
        mailbox_tx: watch::Sender<Option<MailboxSnapshot>>,
        calendar_tx: watch::Sender<Option<CalendarSnapshot>>,
        wake_tx: watch::Sender<u64>,
        republish_tx: watch::Sender<u64>,
        /// The Slack view's sender, when the rig has a Slack feed.
        slack_tx: Option<watch::Sender<nostromo::data::slack::source::SlackView>>,
        /// The consent state's sender, when the rig has a consent channel.
        consent_tx: Option<watch::Sender<Option<FredArchiveConsentState>>>,
        /// The archive rows' sender, when the rig has an archive channel.
        archive_tx: Option<watch::Sender<Vec<FredArchiveRow>>>,
    }

    fn fred_rig(mailbox: Option<MailboxSnapshot>, calendar: Option<CalendarSnapshot>) -> FredRig {
        fred_rig_with_slack(mailbox, calendar, None)
    }

    /// As [`fred_rig`], with a Slack feed that this host runs (`Here`).
    fn fred_rig_with_slack(
        mailbox: Option<MailboxSnapshot>,
        calendar: Option<CalendarSnapshot>,
        slack: Option<nostromo::data::slack::source::SlackView>,
    ) -> FredRig {
        fred_rig_full(mailbox, calendar, slack, None, None)
    }

    /// As [`fred_rig`], with a consent channel that starts at `consent`
    /// (`None`: the consent service is not built yet).
    fn fred_rig_with_consent(
        mailbox: Option<MailboxSnapshot>,
        consent: Option<FredArchiveConsentState>,
    ) -> FredRig {
        fred_rig_full(mailbox, Some(healthy_calendar()), None, Some(consent), None)
    }

    /// As [`fred_rig`] with healthy sources, and an archive channel that starts
    /// at `rows`.
    fn fred_rig_with_archive(rows: Vec<FredArchiveRow>) -> FredRig {
        fred_rig_full(
            Some(healthy_mailbox()),
            Some(healthy_calendar()),
            None,
            None,
            Some(rows),
        )
    }

    fn fred_rig_full(
        mailbox: Option<MailboxSnapshot>,
        calendar: Option<CalendarSnapshot>,
        slack: Option<nostromo::data::slack::source::SlackView>,
        consent: Option<Option<FredArchiveConsentState>>,
        archive: Option<Vec<FredArchiveRow>>,
    ) -> FredRig {
        let (consent_tx, consent_rx) = consent.map(watch::channel).unzip();
        let (archive_tx, archive_rx) = archive.map(watch::channel).unzip();
        let (tx, rx) = broadcast::channel(16);
        let (mailbox_tx, mailbox_rx) = watch::channel(mailbox);
        let (calendar_tx, calendar_rx) = watch::channel(calendar);
        let (republish_tx, republish_rx) = watch::channel(0u64);
        let (wake_tx, wake_rx) = watch::channel(0u64);
        let (slack_tx, feed) = match slack {
            Some(view) => {
                let (slack_tx, slack_rx) = watch::channel(view);
                let feed = SlackFeed {
                    rx: slack_rx,
                    hosting: nostromo::data::slack::wire::SlackHosting::Here,
                };
                (Some(slack_tx), Some(feed))
            }
            None => (None, None),
        };
        tokio::spawn(run_fred_broadcaster(
            tx,
            mailbox_rx,
            calendar_rx,
            feed,
            consent_rx,
            archive_rx,
            republish_rx,
            wake_rx,
            Freshness::default(),
            Default::default(),
        ));
        FredRig {
            rx,
            mailbox_tx,
            calendar_tx,
            wake_tx,
            republish_tx,
            slack_tx,
            consent_tx,
            archive_tx,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_fred_frame_has_a_needs_you_list_that_is_unknown_when_no_source_has_read_yet()
    {
        let mut rig = fred_rig(None, None);
        let (needs_you, states) = needs_you_of(next_frame(&mut rig.rx).await);
        assert_eq!(needs_you.summary, fred_needs_you::NeedsYouSummary::Unknown);
        assert!(needs_you.rows.is_empty());
        assert_eq!(needs_you.count, 0);
        assert_eq!(
            states.get(&fred_needs_you::FredSourceKind::Mail),
            Some(&fred_needs_you::FredSourceState::CatchingUp)
        );
        assert_eq!(
            states.get(&fred_needs_you::FredSourceKind::Calendar),
            Some(&fred_needs_you::FredSourceState::CatchingUp)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn healthy_empty_sources_make_the_first_fred_frame_clear_and_checked() {
        use fred_needs_you::{FredSourceKind::*, FredSourceState::Checked, NeedsYouSummary};
        let mut rig = fred_rig(Some(healthy_mailbox()), Some(healthy_calendar()));
        let (needs_you, states) = needs_you_of(next_frame(&mut rig.rx).await);
        assert_eq!(needs_you.summary, NeedsYouSummary::Clear);
        assert_eq!(states.get(&Mail), Some(&Checked));
        assert_eq!(states.get(&Calendar), Some(&Checked));
    }

    #[tokio::test(start_paused = true)]
    async fn after_a_wake_both_sources_are_catching_up_until_each_publishes_again() {
        use fred_needs_you::{
            FredSourceKind::*,
            FredSourceState::{CatchingUp, Checked},
            NeedsYouSummary,
        };
        let mut rig = fred_rig(Some(healthy_mailbox()), Some(healthy_calendar()));
        let (needs_you, _) = needs_you_of(next_frame(&mut rig.rx).await);
        assert_eq!(needs_you.summary, NeedsYouSummary::Clear);

        // The machine woke.
        rig.wake_tx.send_modify(|n| *n += 1);
        let (needs_you, states) = needs_you_of(next_frame(&mut rig.rx).await);
        assert_eq!(states.get(&Mail), Some(&CatchingUp));
        assert_eq!(states.get(&Calendar), Some(&CatchingUp));
        assert_eq!(
            needs_you.summary,
            NeedsYouSummary::Unknown,
            "nothing is listed but nothing is proven either"
        );

        // The mail source reads again: only mail is back.
        rig.mailbox_tx.send(Some(healthy_mailbox())).unwrap();
        let (_, states) = needs_you_of(next_frame(&mut rig.rx).await);
        assert_eq!(states.get(&Mail), Some(&Checked));
        assert_eq!(states.get(&Calendar), Some(&CatchingUp));

        // And then the calendar: everything is checked and clear again.
        rig.calendar_tx.send(Some(healthy_calendar())).unwrap();
        let (needs_you, states) = needs_you_of(next_frame(&mut rig.rx).await);
        assert_eq!(states.get(&Mail), Some(&Checked));
        assert_eq!(states.get(&Calendar), Some(&Checked));
        assert_eq!(needs_you.summary, NeedsYouSummary::Clear);
    }

    #[tokio::test(start_paused = true)]
    async fn a_woken_source_keeps_saying_catching_up_in_every_frame_until_it_publishes() {
        use fred_needs_you::{FredSourceKind::*, FredSourceState::CatchingUp};
        let mut rig = fred_rig(Some(healthy_mailbox()), Some(healthy_calendar()));
        next_frame(&mut rig.rx).await;
        rig.wake_tx.send_modify(|n| *n += 1);
        next_frame(&mut rig.rx).await;

        // Another frame comes for an unrelated reason (the 30 s tick).
        tokio::time::advance(FRED_REBROADCAST).await;
        let_the_broadcaster_run().await;
        let (_, states) = needs_you_of(rig.rx.try_recv().expect("the periodic frame"));
        assert_eq!(states.get(&Mail), Some(&CatchingUp));
        assert_eq!(states.get(&Calendar), Some(&CatchingUp));
    }

    #[tokio::test(start_paused = true)]
    async fn a_second_wake_while_a_source_is_still_behind_changes_nothing_it_is_still_catching_up()
    {
        use fred_needs_you::{FredSourceKind::*, FredSourceState::CatchingUp};
        let mut rig = fred_rig(Some(healthy_mailbox()), Some(healthy_calendar()));
        next_frame(&mut rig.rx).await;
        rig.wake_tx.send_modify(|n| *n += 1);
        next_frame(&mut rig.rx).await;
        rig.wake_tx.send_modify(|n| *n += 1);
        let (_, states) = needs_you_of(next_frame(&mut rig.rx).await);
        assert_eq!(states.get(&Mail), Some(&CatchingUp));
        assert_eq!(states.get(&Calendar), Some(&CatchingUp));
    }

    #[tokio::test(start_paused = true)]
    async fn the_fred_state_is_sent_again_after_thirty_seconds_with_nothing_changed() {
        let mut rig = fred_rig(Some(healthy_mailbox()), Some(healthy_calendar()));
        next_frame(&mut rig.rx).await;
        nothing_for_a_moment(&mut rig.rx).await;

        // 29 s in: still quiet.
        tokio::time::advance(std::time::Duration::from_secs(28)).await;
        let_the_broadcaster_run().await;
        assert!(rig.rx.try_recv().is_err(), "no frame before the 30 s mark");

        // Past 30 s: one frame, and it still carries the Needs-you list.
        tokio::time::advance(std::time::Duration::from_secs(2)).await;
        let_the_broadcaster_run().await;
        let (needs_you, _) = needs_you_of(rig.rx.try_recv().expect("a frame after 30 s"));
        assert_eq!(needs_you.summary, fred_needs_you::NeedsYouSummary::Clear);

        // And again 30 s after that.
        tokio::time::advance(std::time::Duration::from_secs(30)).await;
        let_the_broadcaster_run().await;
        assert!(rig.rx.try_recv().is_ok(), "the next periodic frame");
    }

    #[tokio::test(start_paused = true)]
    async fn unread_mail_and_a_pending_invite_reach_the_frame_as_needs_you_rows() {
        use nostromo::data::{fred_calendar::CalendarEvent, fred_mailbox::MailboxItem};
        let now = chrono::Utc::now();
        let mailbox = MailboxSnapshot {
            unread_count: 1,
            items: vec![MailboxItem {
                id: "m1".to_owned(),
                from: "Alice <alice@example.com>".to_owned(),
                subject: "Numbers".to_owned(),
                received_at: Some(now),
                ..Default::default()
            }],
            state: nostromo::data::work::model::SourceState::Fresh,
            updated_at: Some(now),
            ..Default::default()
        };
        let calendar = CalendarSnapshot {
            pending_invites: vec![CalendarEvent {
                id: "i1".to_owned(),
                title: "Offsite".to_owned(),
                start: Some(now + chrono::Duration::days(2)),
                status: "notResponded".to_owned(),
                response_status: "notResponded".to_owned(),
                ..Default::default()
            }],
            ..healthy_calendar()
        };
        let mut rig = fred_rig(Some(mailbox), Some(calendar));
        let (needs_you, _) = needs_you_of(next_frame(&mut rig.rx).await);
        let ids: Vec<&str> = needs_you.rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["invite:i1", "mail:m1"]);
        assert_eq!(needs_you.count, 2);
        assert_eq!(needs_you.summary, fred_needs_you::NeedsYouSummary::HasItems);
    }

    // ── Fred broadcaster: a frame identical to the last one sent is not sent again ──

    fn slack_view(unread: u32) -> nostromo::data::slack::source::SlackView {
        use nostromo::data::slack::{
            model::ConvKind,
            source::{ConversationSummary, SlackView},
        };
        SlackView {
            input: fred_needs_you::SlackInput {
                status: fred_needs_you::FredSourceStatus {
                    source: fred_needs_you::FredSourceKind::Slack,
                    state: fred_needs_you::FredSourceState::Live,
                    checked_at: None,
                    retry_at: None,
                    failing_accounts: Vec::new(),
                    has_data: true,
                    reason: None,
                },
                rows: Vec::new(),
            },
            reason: None,
            mark_read_available: false,
            live_reason: None,
            team: None,
            me: None,
            me_user_id: None,
            conversations: vec![ConversationSummary {
                id: "C1".to_owned(),
                kind: ConvKind::Public,
                name: "general".to_owned(),
                is_ext_shared: false,
                unread,
                mentions: 0,
                latest: None,
            }],
        }
    }

    /// Everything the receiver has waiting, in order. A receiver that lagged
    /// fails the test here: these tests give it no reason to.
    fn drain(rx: &mut broadcast::Receiver<ServerMsg>) -> Vec<ServerMsg> {
        let mut got = Vec::new();
        loop {
            match rx.try_recv() {
                Ok(m) => got.push(m),
                Err(broadcast::error::TryRecvError::Empty) => return got,
                Err(e) => panic!("the 16-slot receiver must not lag or close, got {e:?}"),
            }
        }
    }

    fn kinds(frames: &[ServerMsg]) -> Vec<&'static str> {
        frames
            .iter()
            .map(|m| match m {
                ServerMsg::FredState { .. } => "fred_state",
                ServerMsg::SlackState { .. } => "slack_state",
                _ => "other",
            })
            .collect()
    }

    fn unread_in_fred(frame: &ServerMsg) -> usize {
        match frame {
            ServerMsg::FredState { mailbox, .. } => mailbox.unread_count,
            other => panic!("expected a FredState, got {other:?}"),
        }
    }

    fn unread_in_slack(frame: &ServerMsg) -> u32 {
        match frame {
            ServerMsg::SlackState { conversations, .. } => conversations[0].unread,
            other => panic!("expected a SlackState, got {other:?}"),
        }
    }

    /// A rig with a Slack feed whose first two frames (fred, slack) are already read.
    async fn rig_after_its_first_frames(
        slack_unread: u32,
    ) -> (FredRig, MailboxSnapshot, CalendarSnapshot) {
        let (mailbox, calendar) = (healthy_mailbox(), healthy_calendar());
        let mut rig = fred_rig_with_slack(
            Some(mailbox.clone()),
            Some(calendar.clone()),
            Some(slack_view(slack_unread)),
        );
        let_the_broadcaster_run().await;
        assert_eq!(
            kinds(&drain(&mut rig.rx)),
            ["fred_state", "slack_state"],
            "the first turn sends both frames"
        );
        (rig, mailbox, calendar)
    }

    #[tokio::test(start_paused = true)]
    async fn a_thousand_identical_mailbox_notifications_send_at_most_one_more_fred_state() {
        let snapshot = healthy_mailbox();
        let mut rig = fred_rig(Some(snapshot.clone()), Some(healthy_calendar()));
        assert!(matches!(
            next_frame(&mut rig.rx).await,
            ServerMsg::FredState { .. }
        ));
        let mut fred_states = 1;
        for _ in 0..1000 {
            rig.mailbox_tx.send_replace(Some(snapshot.clone()));
            let_the_broadcaster_run().await;
            fred_states += kinds(&drain(&mut rig.rx))
                .iter()
                .filter(|k| **k == "fred_state")
                .count();
        }
        // measured: 1 (first frame only)
        assert!(
            fred_states <= 2,
            "{fred_states} fred_state frames were sent for the first turn and 1000 identical notifications"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_thousand_identical_slack_notifications_send_no_more_slack_state_and_no_more_fred_state(
    ) {
        let view = slack_view(2);
        let (mut rig, _, _) = rig_after_its_first_frames(2).await;
        let (mut fred_states, mut slack_states) = (0, 0);
        for _ in 0..1000 {
            rig.slack_tx.as_ref().unwrap().send_replace(view.clone());
            let_the_broadcaster_run().await;
            for kind in kinds(&drain(&mut rig.rx)) {
                match kind {
                    "fred_state" => fred_states += 1,
                    "slack_state" => slack_states += 1,
                    _ => {}
                }
            }
        }
        assert_eq!(
            (fred_states, slack_states),
            (0, 0),
            "extra (fred_state, slack_state) frames after 1000 identical Slack notifications"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_different_mailbox_snapshot_sends_exactly_one_new_fred_state() {
        let mut rig = fred_rig(Some(healthy_mailbox()), Some(healthy_calendar()));
        next_frame(&mut rig.rx).await;

        rig.mailbox_tx.send_replace(Some(MailboxSnapshot {
            unread_count: 3,
            ..healthy_mailbox()
        }));
        let_the_broadcaster_run().await;
        let frames = drain(&mut rig.rx);
        assert_eq!(kinds(&frames), ["fred_state"]);
        assert_eq!(unread_in_fred(&frames[0]), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_changed_slack_view_sends_exactly_one_new_slack_state() {
        let (mut rig, _, _) = rig_after_its_first_frames(2).await;

        rig.slack_tx.as_ref().unwrap().send_replace(slack_view(5));
        let_the_broadcaster_run().await;
        let frames = drain(&mut rig.rx);
        assert_eq!(
            kinds(&frames),
            ["slack_state"],
            "Fred's own state did not change, so only slack_state goes out"
        );
        assert_eq!(unread_in_slack(&frames[0]), 5);
    }

    #[tokio::test(start_paused = true)]
    async fn a_mailbox_that_changes_and_changes_back_sends_a_fred_state_each_time() {
        let a = healthy_mailbox();
        let b = MailboxSnapshot {
            unread_count: 3,
            ..a.clone()
        };
        let mut rig = fred_rig(Some(a.clone()), Some(healthy_calendar()));
        assert_eq!(unread_in_fred(&next_frame(&mut rig.rx).await), 0);

        rig.mailbox_tx.send_replace(Some(b));
        let_the_broadcaster_run().await;
        let frames = drain(&mut rig.rx);
        assert_eq!(kinds(&frames), ["fred_state"]);
        assert_eq!(unread_in_fred(&frames[0]), 3);

        // Back to what the first frame said: still different from the last one sent.
        rig.mailbox_tx.send_replace(Some(a));
        let_the_broadcaster_run().await;
        let frames = drain(&mut rig.rx);
        assert_eq!(kinds(&frames), ["fred_state"]);
        assert_eq!(unread_in_fred(&frames[0]), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slack_view_that_changes_and_changes_back_sends_a_slack_state_each_time() {
        let (mut rig, _, _) = rig_after_its_first_frames(2).await;
        let slack_tx = rig.slack_tx.take().unwrap();

        slack_tx.send_replace(slack_view(5));
        let_the_broadcaster_run().await;
        let frames = drain(&mut rig.rx);
        assert_eq!(kinds(&frames), ["slack_state"]);
        assert_eq!(unread_in_slack(&frames[0]), 5);

        slack_tx.send_replace(slack_view(2));
        let_the_broadcaster_run().await;
        let frames = drain(&mut rig.rx);
        assert_eq!(kinds(&frames), ["slack_state"]);
        assert_eq!(unread_in_slack(&frames[0]), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_client_is_not_lagged_by_identical_notifications_and_gets_every_forced_frame_in_order(
    ) {
        use fred_needs_you::{FredSourceKind::*, FredSourceState::CatchingUp};
        let mailbox = healthy_mailbox();
        let view = slack_view(2);
        let mut rig = fred_rig_with_slack(
            Some(mailbox.clone()),
            Some(healthy_calendar()),
            Some(view.clone()),
        );
        let_the_broadcaster_run().await;

        // This client reads nothing while 1000 identical notifications come in.
        for _ in 0..1000 {
            rig.mailbox_tx.send_replace(Some(mailbox.clone()));
            let_the_broadcaster_run().await;
            rig.slack_tx.as_ref().unwrap().send_replace(view.clone());
            let_the_broadcaster_run().await;
        }
        // Then three forced turns, each given time to run on its own.
        rig.wake_tx.send_modify(|n| *n += 1);
        let_the_broadcaster_run().await;
        rig.republish_tx.send_modify(|n| *n += 1);
        let_the_broadcaster_run().await;
        tokio::time::advance(FRED_REBROADCAST).await;
        let_the_broadcaster_run().await;

        let frames = drain(&mut rig.rx);
        assert_eq!(
            kinds(&frames),
            [
                "fred_state",  // the first turn
                "slack_state", //
                "fred_state",  // the wake
                "slack_state", //
                "fred_state",  // the republish
                "slack_state", //
                "fred_state",  // the 30 s tick
            ]
        );
        let (_, states) = needs_you_of(frames[2].clone());
        assert_eq!(states.get(&Mail), Some(&CatchingUp));
        assert_eq!(states.get(&Calendar), Some(&CatchingUp));
    }

    #[tokio::test(start_paused = true)]
    async fn a_republish_with_nothing_changed_sends_both_frames_again() {
        let (mut rig, _, _) = rig_after_its_first_frames(2).await;

        rig.republish_tx.send_modify(|n| *n += 1);
        let_the_broadcaster_run().await;
        assert_eq!(
            kinds(&drain(&mut rig.rx)),
            ["fred_state", "slack_state"],
            "a republish refills a cache that lost both frames"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_wake_sends_both_frames_with_the_sources_catching_up() {
        use fred_needs_you::{FredSourceKind::*, FredSourceState::CatchingUp};
        let (mut rig, _, _) = rig_after_its_first_frames(2).await;

        rig.wake_tx.send_modify(|n| *n += 1);
        let_the_broadcaster_run().await;
        let frames = drain(&mut rig.rx);
        assert_eq!(kinds(&frames), ["fred_state", "slack_state"]);
        let (_, states) = needs_you_of(frames[0].clone());
        assert_eq!(states.get(&Mail), Some(&CatchingUp));
        assert_eq!(states.get(&Calendar), Some(&CatchingUp));
    }

    #[tokio::test(start_paused = true)]
    async fn a_second_wake_with_nothing_changed_still_sends_both_frames() {
        let (mut rig, _, _) = rig_after_its_first_frames(2).await;

        rig.wake_tx.send_modify(|n| *n += 1);
        let_the_broadcaster_run().await;
        let first = drain(&mut rig.rx);
        assert_eq!(kinds(&first), ["fred_state", "slack_state"]);

        rig.wake_tx.send_modify(|n| *n += 1);
        let_the_broadcaster_run().await;
        let second = drain(&mut rig.rx);
        assert_eq!(
            serde_json::to_vec(&first[0]).unwrap(),
            serde_json::to_vec(&second[0]).unwrap(),
            "premise: the two wakes send byte-identical fred_state frames"
        );
        assert_eq!(
            kinds(&second),
            ["fred_state", "slack_state"],
            "a wake is always sent, even when it repeats the last frame"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_quiet_thirty_second_tick_sends_fred_state_and_no_slack_state() {
        let (mut rig, _, _) = rig_after_its_first_frames(2).await;

        for _ in 0..2 {
            tokio::time::advance(FRED_REBROADCAST).await;
            let_the_broadcaster_run().await;
            assert_eq!(
                kinds(&drain(&mut rig.rx)),
                ["fred_state"],
                "the tick repeats fred_state (rows age out) and never slack_state"
            );
        }
    }

    // ── Fred broadcaster: the archive consent state ───────────────────────────

    fn consent(status: FredArchiveConsentStatus) -> FredArchiveConsentState {
        FredArchiveConsentState {
            status,
            prompt: None,
            message: None,
        }
    }

    /// A `needs_consent` state whose sign-in is waiting for the user.
    fn pending_consent() -> FredArchiveConsentState {
        FredArchiveConsentState {
            prompt: Some(nostromo::data::graph_client::DeviceFlowPrompt {
                verification_uri: "https://example.com/device".to_owned(),
                user_code: "ABCD-EFGH".to_owned(),
                expires_at: chrono::Utc::now() + chrono::Duration::minutes(15),
                kind: "device_code".to_owned(),
                account: None,
                provider: Some("microsoft".to_owned()),
                notice: None,
            }),
            ..consent(FredArchiveConsentStatus::NeedsConsent)
        }
    }

    fn unread_mailbox() -> MailboxSnapshot {
        MailboxSnapshot {
            unread_count: 1,
            items: vec![nostromo::data::fred_mailbox::MailboxItem {
                id: "m1".to_owned(),
                from: "Alice <alice@example.com>".to_owned(),
                subject: "Numbers".to_owned(),
                received_at: Some(chrono::Utc::now()),
                ..Default::default()
            }],
            state: nostromo::data::work::model::SourceState::Fresh,
            ..healthy_mailbox()
        }
    }

    fn json<T: serde::Serialize>(value: &T) -> serde_json::Value {
        serde_json::to_value(value).expect("serializable")
    }

    /// The one frame waiting after the broadcaster has had its turn. Time is
    /// paused and not advanced, so the 30 s tick cannot be what sent it.
    async fn the_one_fred_state_sent_at_once(rig: &mut FredRig) -> ServerMsg {
        let_the_broadcaster_run().await;
        let mut frames = drain(&mut rig.rx);
        assert_eq!(kinds(&frames), ["fred_state"]);
        frames.remove(0)
    }

    fn mailbox_of(frame: ServerMsg) -> MailboxSnapshot {
        match frame {
            ServerMsg::FredState { mailbox, .. } => mailbox,
            other => panic!("expected a FredState, got {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_fred_state_carries_the_consent_state_before_any_mail_has_arrived() {
        let state = pending_consent();
        let mut rig = fred_rig_with_consent(None, Some(state.clone()));
        let mailbox = mailbox_of(the_one_fred_state_sent_at_once(&mut rig).await);
        assert_eq!(json(&mailbox.archive), json(&state));
    }

    #[tokio::test(start_paused = true)]
    async fn a_consent_change_alone_sends_a_new_fred_state_at_once_with_the_same_mail() {
        // The consent service is not built yet: nothing is claimed about archive.
        let mut rig = fred_rig_with_consent(Some(unread_mailbox()), None);
        let first = mailbox_of(the_one_fred_state_sent_at_once(&mut rig).await);
        assert!(first.archive.is_none());

        let consent_tx = rig.consent_tx.take().expect("a consent channel");
        for status in [
            FredArchiveConsentStatus::NeedsConsent,
            FredArchiveConsentStatus::Granted,
            FredArchiveConsentStatus::Off,
        ] {
            consent_tx.send_replace(Some(consent(status)));
            let mut mailbox = mailbox_of(the_one_fred_state_sent_at_once(&mut rig).await);
            assert_eq!(json(&mailbox.archive), json(&consent(status)));
            mailbox.archive = None;
            assert_eq!(json(&mailbox), json(&first), "the mail changed");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_pending_or_declined_consent_leaves_mail_health_sign_in_and_needs_you_as_they_were() {
        let mut rig = fred_rig_with_consent(
            Some(unread_mailbox()),
            Some(consent(FredArchiveConsentStatus::Off)),
        );
        // Everything a frame says apart from the consent state itself.
        let rest = |frame: ServerMsg| {
            let ServerMsg::FredState {
                mailbox,
                needs_you,
                sources,
                ..
            } = frame
            else {
                panic!("expected a FredState frame");
            };
            (
                json(&mailbox.state),
                mailbox.error,
                json(&mailbox.auth_prompt),
                json(&needs_you),
                json(&sources),
            )
        };
        let before = rest(the_one_fred_state_sent_at_once(&mut rig).await);
        let consent_tx = rig.consent_tx.take().expect("a consent channel");

        for state in [
            pending_consent(),
            consent(FredArchiveConsentStatus::Declined),
        ] {
            consent_tx.send_replace(Some(state));
            let after = rest(the_one_fred_state_sent_at_once(&mut rig).await);
            assert_eq!(after, before);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn losing_the_consent_channel_keeps_the_last_state_and_mail_changes_still_arrive() {
        let granted = consent(FredArchiveConsentStatus::Granted);
        let mut rig = fred_rig_with_consent(Some(healthy_mailbox()), Some(granted.clone()));
        the_one_fred_state_sent_at_once(&mut rig).await;

        drop(rig.consent_tx.take());
        let_the_broadcaster_run().await;
        rig.mailbox_tx.send_replace(Some(unread_mailbox()));

        let mailbox = mailbox_of(the_one_fred_state_sent_at_once(&mut rig).await);
        assert_eq!(mailbox.unread_count, 1);
        assert_eq!(json(&mailbox.archive), json(&granted));
    }

    // ── Fred broadcaster: the archive rows ────────────────────────────────────

    fn archive_rows() -> Vec<FredArchiveRow> {
        vec![
            FredArchiveRow {
                message_id: "m1".to_owned(),
                state: FredArchiveState::Pending,
            },
            FredArchiveRow {
                message_id: "m2".to_owned(),
                state: FredArchiveState::Archived,
            },
        ]
    }

    fn archive_of(frame: ServerMsg) -> Vec<FredArchiveRow> {
        match frame {
            ServerMsg::FredState { archive, .. } => archive,
            other => panic!("expected a FredState, got {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_archive_change_alone_sends_one_fred_state_and_clearing_it_drops_the_key() {
        let mut rig = fred_rig_with_archive(Vec::new());
        the_one_fred_state_sent_at_once(&mut rig).await;
        let archive_tx = rig.archive_tx.take().expect("an archive channel");

        archive_tx.send_replace(archive_rows());
        let frame = the_one_fred_state_sent_at_once(&mut rig).await;
        assert!(json(&frame).get("archive").is_some());
        assert_eq!(archive_of(frame), archive_rows());

        archive_tx.send_replace(Vec::new());
        let frame = the_one_fred_state_sent_at_once(&mut rig).await;
        assert!(
            json(&frame).get("archive").is_none(),
            "an empty archive list is omitted from the wire"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn losing_the_archive_channel_keeps_the_last_rows_and_mail_changes_still_arrive() {
        let mut rig = fred_rig_with_archive(archive_rows());
        let first = the_one_fred_state_sent_at_once(&mut rig).await;
        assert_eq!(archive_of(first), archive_rows());

        drop(rig.archive_tx.take());
        let_the_broadcaster_run().await;
        rig.mailbox_tx.send_replace(Some(unread_mailbox()));

        let frame = the_one_fred_state_sent_at_once(&mut rig).await;
        assert_eq!(archive_of(frame.clone()), archive_rows());
        assert_eq!(mailbox_of(frame).unread_count, 1);
    }

    // ── a client that connects after frames were skipped ──────────────────────

    /// A daemon socket in a temp dir, as the integration tests bind one.
    fn bound_server() -> (Server, PathBuf, tempfile::TempDir) {
        let tmp = tempfile::TempDir::new().unwrap();
        let socket_path = tmp.path().join("test.sock");
        let session_mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
            tmp.path().join("sessions.json"),
        )));
        let server = Server::bind(
            &socket_path,
            session_mgr,
            tmp.path().join("perri-state"),
            Arc::new(Mutex::new(DecisionRegistry::new())),
            Arc::new(nostromo::ipc::peer_verify::testing::FakePeerVerifier::always_app()),
            false,
            nostromo::terminal::TerminalManager::in_memory(),
        )
        .expect("bind unix socket");
        (server, socket_path, tmp)
    }

    async fn client_send(s: &mut tokio::net::UnixStream, msg: &nostromo::ipc::protocol::ClientMsg) {
        nostromo::ipc::codec::write_frame(s, &serde_json::to_vec(msg).unwrap())
            .await
            .expect("write");
    }

    async fn client_recv(s: &mut tokio::net::UnixStream) -> ServerMsg {
        let bytes =
            tokio::time::timeout(Duration::from_secs(5), nostromo::ipc::codec::read_frame(s))
                .await
                .expect("timed out waiting for a frame")
                .expect("read frame");
        serde_json::from_slice(&bytes).unwrap()
    }

    /// Connect, subscribe to `fred`, and read everything up to a Pong: what a
    /// client that arrives now is told at once.
    async fn what_a_new_fred_client_is_told(socket: &std::path::Path) -> Vec<ServerMsg> {
        use nostromo::ipc::protocol::{ClientMsg, Topic, PROTOCOL_VERSION};
        let mut s = tokio::net::UnixStream::connect(socket)
            .await
            .expect("unix connect");
        client_send(
            &mut s,
            &ClientMsg::Hello {
                capabilities: Vec::new(),
                client_id: "fred-dedup-it".into(),
                protocol_version: PROTOCOL_VERSION,
                client_kind: None,
                client_build: None,
                role: None,
            },
        )
        .await;
        match client_recv(&mut s).await {
            ServerMsg::Welcome { .. } => {}
            other => panic!("expected a Welcome, got {other:?}"),
        }
        client_send(
            &mut s,
            &ClientMsg::Subscribe {
                topics: vec![Topic::Fred],
                renders_decisions: false,
                renders_approvals: false,
                capabilities: vec![],
                operator_nonce: None,
                resume: Default::default(),
                seq_epoch: None,
            },
        )
        .await;
        client_send(&mut s, &ClientMsg::Ping).await;
        let mut frames = Vec::new();
        loop {
            match client_recv(&mut s).await {
                ServerMsg::Pong => return frames,
                other => frames.push(other),
            }
        }
    }

    fn has_fred_state_with_unread(frames: &[ServerMsg], unread: usize) -> bool {
        frames.iter().any(
            |m| matches!(m, ServerMsg::FredState { mailbox, .. } if mailbox.unread_count == unread),
        )
    }

    /// The broadcaster on a real server's channels, its mailbox saying 7 unread.
    struct LiveBroadcaster {
        mailbox_tx: watch::Sender<Option<MailboxSnapshot>>,
        snapshot: MailboxSnapshot,
        // Held so the broadcaster does not see its other inputs close.
        _calendar_tx: watch::Sender<Option<CalendarSnapshot>>,
        _wake_tx: watch::Sender<u64>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Drop for LiveBroadcaster {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    fn broadcaster_on(server: &Server) -> LiveBroadcaster {
        let snapshot = MailboxSnapshot {
            unread_count: 7,
            ..healthy_mailbox()
        };
        let (mailbox_tx, mailbox_rx) = watch::channel(Some(snapshot.clone()));
        let (calendar_tx, calendar_rx) = watch::channel(Some(healthy_calendar()));
        let (wake_tx, wake_rx) = watch::channel(0u64);
        let task = tokio::spawn(run_fred_broadcaster(
            server.tx.clone(),
            mailbox_rx,
            calendar_rx,
            None,
            None,
            None,
            server.subscribe_republish(),
            wake_rx,
            Freshness::default(),
            Default::default(),
        ));
        LiveBroadcaster {
            mailbox_tx,
            snapshot,
            _calendar_tx: calendar_tx,
            _wake_tx: wake_tx,
            task,
        }
    }

    #[tokio::test]
    async fn a_client_that_connects_after_identical_notifications_were_skipped_is_replayed_the_current_fred_state(
    ) {
        let (server, socket, _tmp) = bound_server();
        let live = broadcaster_on(&server);
        let_the_broadcaster_run().await;
        for _ in 0..1000 {
            live.mailbox_tx.send_replace(Some(live.snapshot.clone()));
            let_the_broadcaster_run().await;
        }

        let frames = what_a_new_fred_client_is_told(&socket).await;
        assert!(
            has_fred_state_with_unread(&frames, 7),
            "a new client was not replayed the current fred_state, got {frames:?}"
        );
    }

    #[tokio::test]
    async fn a_client_that_connects_after_the_cache_lagged_is_replayed_fred_state_again_promptly() {
        let (server, socket, _tmp) = bound_server();
        let live = broadcaster_on(&server);
        let_the_broadcaster_run().await;
        for _ in 0..50 {
            live.mailbox_tx.send_replace(Some(live.snapshot.clone()));
            let_the_broadcaster_run().await;
        }

        // More frames than the channel holds, sent without a pause: the
        // retained-frame cache lags and loses the fred_state it held.
        for _ in 0..600 {
            server.broadcast(ServerMsg::Pong);
        }
        // The refill: a fred_state must follow on the channel.
        let mut after = server.tx.subscribe();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match after.recv().await {
                    Ok(ServerMsg::FredState { .. }) => return,
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(e) => panic!("the server channel closed: {e:?}"),
                }
            }
        })
        .await
        .expect("no fred_state was sent after the cache lagged");
        let_the_broadcaster_run().await;

        let frames = what_a_new_fred_client_is_told(&socket).await;
        assert!(
            has_fred_state_with_unread(&frames, 7),
            "a new client was not replayed fred_state after the lag, got {frames:?}"
        );
    }

    #[tokio::test]
    async fn the_teri_broadcaster_publishes_its_current_state_again_when_asked_to_republish() {
        use nostromo::data::teri_todos::TeriTodosSnapshot;
        let (tx, mut rx) = broadcast::channel(16);
        let (_todos_tx, todos_rx) = watch::channel(Some(TeriTodosSnapshot {
            stale: true,
            ..Default::default()
        }));
        let (republish_tx, republish_rx) = watch::channel(0u64);
        tokio::spawn(run_teri_broadcaster(todos_rx, tx, republish_rx));

        assert!(matches!(next_frame(&mut rx).await, ServerMsg::TeriState { todos } if todos.stale));
        nothing_for_a_moment(&mut rx).await;

        republish_tx.send_modify(|g| *g += 1);
        assert!(
            matches!(next_frame(&mut rx).await, ServerMsg::TeriState { todos } if todos.stale),
            "a republish request must re-send TeriState without waiting for the source"
        );
    }
    fn big_todos(n: i64, body_bytes: usize) -> nostromo::data::teri_todos::TeriTodosSnapshot {
        use nostromo::data::teri_todos::{TeriTodo, TeriTodosSnapshot};
        TeriTodosSnapshot {
            generated_at: Some(chrono::Utc::now()),
            items: (1..=n)
                .map(|i| TeriTodo {
                    id: i,
                    title: format!("Todo {i}"),
                    status: "open".into(),
                    priority: 2,
                    due_date: None,
                    jira_key: None,
                    body: Some(format!("body {i}: {}", "é".repeat(body_bytes / 2))),
                })
                .collect(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn the_teri_broadcast_frame_stays_under_the_frame_limit_even_for_huge_todo_bodies() {
        use nostromo::ipc::protocol::MAX_FRAME_LEN;
        let (tx, mut rx) = broadcast::channel(16);
        let (todos_tx, todos_rx) = watch::channel(Some(big_todos(500, 10 * 1024)));
        let (republish_tx, republish_rx) = watch::channel(0u64);
        tokio::spawn(run_teri_broadcaster(todos_rx, tx, republish_rx));

        let frame_len = |msg: &ServerMsg| {
            assert!(matches!(msg, ServerMsg::TeriState { .. }));
            serde_json::to_vec(msg).unwrap().len()
        };
        let first = next_frame(&mut rx).await;
        let len = frame_len(&first);
        assert!(
            len < MAX_FRAME_LEN,
            "initial TeriState frame is {len} bytes, over MAX_FRAME_LEN {MAX_FRAME_LEN}"
        );

        republish_tx.send_modify(|g| *g += 1);
        let again = next_frame(&mut rx).await;
        let len = frame_len(&again);
        assert!(
            len < MAX_FRAME_LEN,
            "republished TeriState frame is {len} bytes, over MAX_FRAME_LEN"
        );

        // The value the hub reads is untouched: full bodies.
        let hub_side = todos_tx.borrow();
        let body = hub_side.as_ref().unwrap().items[0].body.as_deref().unwrap();
        assert_eq!(
            body.len(),
            "body 1: ".len() + 10 * 1024,
            "the watch value keeps the full body"
        );
    }
}
