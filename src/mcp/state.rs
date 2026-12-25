//! Shared state threaded through the MCP server and tool handlers.
//!
//! `McpSharedState` is cheaply cloneable (`Arc`-backed) and safe to pass
//! across task boundaries.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use tokio::sync::{broadcast, mpsc, watch, RwLock};

use crate::{
    data::{
        fred_calendar::CalendarSnapshot,
        fred_mailbox::MailboxSnapshot,
        perri_pr::{no_prs, PrSnapshot, PrSnapshots},
        perri_queue::PrQueueSnapshot,
        rate_limits::{BudgetPosture, RateLimits},
        teri_todos::TeriTodosSnapshot,
        tickets::{TicketCache, TicketRegistry},
        work::hub::WorkHub,
    },
    ipc::{
        decisions::DecisionRegistry, pane_registry::PaneRegistry, protocol::ServerMsg,
        SessionManager,
    },
    mcp::tool_stats::ToolStats,
    mother::{JobsFeed, MotherJob, MotherSourceState, MotherStatus},
};

// ── identity types ─────────────────────────────────────────────────────────────

/// Identity record for a PTY spawned by Nostromo.
///
/// Registered in `McpSharedState::ptys` when a PTY is spawned and removed on
/// `Drop` (or when the view tears down).
#[derive(Debug, Clone)]
pub struct PtyIdentity {
    /// The view that owns this PTY (e.g. `"perri"`, `"fred"`).
    pub view_id: &'static str,
    /// UUID assigned to this specific PTY invocation.
    pub session_id: String,
    /// When the PTY was spawned.
    pub spawned_at: SystemTime,
}

/// Static metadata about a registered view.
#[derive(Debug, Clone)]
pub struct ViewMeta {
    /// Stable lowercase identifier (e.g. `"perri"`).
    pub id: &'static str,
    /// Human-readable title shown in the tab bar.
    pub title: String,
    /// Logical pane ids within this view.
    pub pane_ids: Vec<&'static str>,
}

// ── daemon backend ─────────────────────────────────────────────────────────────

/// Daemon-side state for Perri's mutating MCP tools (`perri.load_pr`,
/// `perri.clear_current_pr`, `perri.set_selected_index`,
/// `perri.get_selected_index`).
///
/// `state_dir: None` means "not wired up" — the daemon MCP server was
/// constructed without Perri's state directory (e.g. `for_test`/`for_daemon`
/// in unit tests). It must never fall back to `Config::default()`, or a test
/// could write into the operator's real `~/.claude/state/perri`. Tools branch
/// on this and return `not_supported` when it's `None`.
#[derive(Clone)]
pub struct PerriDaemonState {
    /// Perri's state directory (holds `current-pr.json`, `queue.dirty`, etc).
    pub state_dir: Option<PathBuf>,
    /// Trigger an immediate current-PR re-fetch.
    ///
    /// `Some(tag)` refetches exactly that focus's pin; `None` refetches every
    /// pinned focus. A pickup in one focus has no reason to spend a GitHub
    /// request on any other focus's PR (D2), and with N focuses pinned that
    /// distinction is the difference between one request and N.
    pub pr_refresh_tx: Option<mpsc::UnboundedSender<Option<String>>>,
    /// Send `()` to trigger an immediate PR-queue re-fetch.
    pub queue_refresh_tx: Option<mpsc::UnboundedSender<()>>,
    /// Agent-scoped selected-queue-row index (see `perri_mutators` D5 — moves
    /// no GUI highlight, just tracks what an agent last selected).
    pub selected_index: Arc<AtomicUsize>,
    /// How long `perri.load_pr` waits for the refetched snapshot to match the
    /// requested `(repo, number)` before returning `pending: true`.
    pub settle_timeout: Duration,
}

impl Default for PerriDaemonState {
    fn default() -> Self {
        Self {
            state_dir: None,
            pr_refresh_tx: None,
            queue_refresh_tx: None,
            selected_index: Arc::new(AtomicUsize::new(0)),
            settle_timeout: Duration::from_secs(12),
        }
    }
}

/// The `ticket` view's provider registry and its short-TTL fetch cache (W4 —
/// curated-agent-views, D5). Held on `DaemonMcpBackend` next to
/// `PerriDaemonState`, for the same reason: this is per-daemon state a
/// tool handler needs regardless of which focus/pane called it.
///
/// `Default` builds an *empty* registry (no providers registered) — correct
/// for every test that doesn't itself exercise a ticket source. Production
/// startup (`src/bin/nostromd.rs`) builds its own with the real `jira`
/// provider registered instead.
#[derive(Clone, Default)]
pub struct TicketRegistryState {
    pub registry: Arc<TicketRegistry>,
    pub cache: Arc<TicketCache>,
}

/// What this daemon allows a pane-writing tool to do across focuses, and what
/// it needs to judge an author's audience (T7). Read from the daemon's config
/// at startup and never changed afterwards: no tool, session, environment
/// variable or network peer can set it.
#[derive(Clone, Debug, Default)]
pub struct PaneWritePolicy {
    /// `[qa] allow_cross_focus_pane_writes`. Off unless the operator's config
    /// file turns it on for a QA run. Default: a session may change panes in
    /// its own focus only.
    pub allow_cross_focus: bool,
    /// A satellite's resolved PHI repository list (`[uplink] phi_repos`
    /// through `resolve_phi_repos`); empty on a primary, whose paired-device
    /// filter has no PHI scope. An author whose focus is in one of them is
    /// local only, exactly as the personal uplink treats that focus.
    pub phi_repos: Vec<String>,
    /// This daemon is a `work`-egress satellite: nothing an agent writes on it
    /// is ever shareable.
    pub work_egress: bool,
}

/// What `nostromo.show_picture` is judged against (agent visuals, V-S1).
/// Read once at startup and never changed by a tool or a peer, like
/// [`PaneWritePolicy`]. `Default` is the safe policy: refuse everything.
#[derive(Clone)]
pub struct VisualPolicy {
    /// `[uplink] url` is set: this daemon is a satellite. False on the primary.
    pub linked: bool,
    pub egress: crate::ipc::devices::Egress,
    pub share_transcripts: bool,
    pub share_pictures: bool,
    /// The resolved PHI list (`resolve_phi_repos`), as `PaneWritePolicy.phi_repos`.
    pub phi_repos: Vec<String>,
    /// The primary's latest Welcome listed `agent_visuals_v1` and the uplink is
    /// up (raised and lowered by the uplink session). Down, every call is
    /// refused `primary_not_ready`.
    pub primary_shows_visuals: Arc<AtomicBool>,
    pub store: Arc<crate::visuals::store::VisualStore>,
}

impl Default for VisualPolicy {
    fn default() -> Self {
        Self {
            linked: false,
            egress: crate::ipc::devices::Egress::Work,
            share_transcripts: false,
            share_pictures: false,
            phi_repos: Vec::new(),
            primary_shows_visuals: Arc::new(AtomicBool::new(false)),
            store: shared_default_store(),
        }
    }
}

/// The store every `VisualPolicy::default()` shares: one private temporary
/// folder per process, made on first use (the policy refuses everything, so
/// nothing is ever put in it; a folder per call would be left behind).
fn shared_default_store() -> Arc<crate::visuals::store::VisualStore> {
    static STORE: std::sync::OnceLock<Arc<crate::visuals::store::VisualStore>> =
        std::sync::OnceLock::new();
    Arc::clone(STORE.get_or_init(|| Arc::new(crate::visuals::store::VisualStore::in_temp_dir())))
}

/// Backend for an MCP server hosted **inside `nostromd`**.
///
/// The macOS app is a separate process talking to the daemon over IPC, so pane
/// tools mutate the daemon-owned [`PaneRegistry`] directly (under its mutex)
/// and fan the result out to every connected client as a `ServerMsg`
/// broadcast. `create_focus` additionally spawns a daemon session.
///
/// Cheap to clone — every field is `Arc`/`Sender`-backed.
#[derive(Clone)]
pub struct DaemonMcpBackend {
    /// Per-focus pane-tree registry (the single source of truth for structure).
    pub pane_registry: Arc<Mutex<PaneRegistry>>,
    /// Daemon session manager — `create_focus` spawns sessions through it.
    pub session_mgr: Arc<Mutex<SessionManager>>,
    /// IPC broadcast channel — pane mutations fan out to all clients here.
    pub broadcast_tx: broadcast::Sender<ServerMsg>,
    /// Perri-specific daemon state (current-PR file writes, selected index).
    pub perri: PerriDaemonState,
    /// Shared decision-modal registry (`nostromo.ask_decision`) — also handed
    /// to `Server::bind` so the IPC layer can route `ClientMsg::DecisionAnswer`
    /// and track `Topic::Decision` subscribers into the same registry.
    pub decisions: Arc<Mutex<DecisionRegistry>>,
    /// The `ticket` view's provider registry + TTL cache (W4 —
    /// curated-agent-views).
    pub tickets: TicketRegistryState,
    /// The agent tracker: boards, bindings, cursors, change logs
    /// (`nostromo.tracker`).
    pub tracker: Arc<crate::tracker::TrackerRegistry>,
    /// What an agent may do with terminals: open one in its own focus, ask
    /// whether a pane is one, and audit a refusal. Nothing that writes to,
    /// reads from or closes one (see `crate::terminal::agent_api`).
    pub terminals: crate::terminal::TerminalAgentApi,
    /// Which focuses a pane-writing tool may target, and how an author's
    /// audience is judged. `Default` is the safe policy: own focus only.
    pub pane_policy: PaneWritePolicy,
    /// What `nostromo.show_picture` is judged against.
    pub visuals: VisualPolicy,
}

// ── shared state ───────────────────────────────────────────────────────────────

/// The tunnel watcher's status now, read on demand, as the closed-facts JSON
/// object the daemon builds (`{"mode": …, "source": …}`). Opaque here: this
/// tree names nothing of the environment-access code.
pub type EnvWatcherStatusSource = Arc<dyn Fn() -> serde_json::Value + Send + Sync>;

/// Cheap-clone shared state passed to all MCP tool handlers.
///
/// Backed by `Arc`s so cloning is O(1).
#[derive(Clone)]
pub struct McpSharedState {
    /// Set when this MCP server is hosted by `nostromd`.
    /// Mutating tools branch on this: `Some` → mutate the daemon registry and
    /// broadcast; `None` → `not_supported` (`requires nostromd`).
    pub daemon: Option<DaemonMcpBackend>,

    /// Metadata about every registered view.  Populated once at startup.
    pub views_meta: Arc<RwLock<Vec<ViewMeta>>>,

    /// Live PTY registry: `nostromo_pty_id` → `PtyIdentity`.
    ///
    /// Keys are the `NOSTROMO_PTY_ID` env var values injected at spawn time.
    pub ptys: Arc<RwLock<HashMap<String, PtyIdentity>>>,

    // ── per-view data receivers (Phase 2) ─────────────────────────────────────
    /// Live Perri PR queue snapshot.
    pub perri_queue_rx: watch::Receiver<Option<PrQueueSnapshot>>,

    /// The keep-awake service (macOS power assertion), when the daemon runs one.
    /// `nostromo.get_daemon_diagnostics` reports its state.
    pub keep_awake: Option<crate::data::keep_awake::KeepAwakeHandle>,

    /// The device-admin slot, for the approval-cards-withheld counter in
    /// `nostromo.get_daemon_diagnostics` (a number only).
    pub device_hub: Option<crate::ipc::device_hub::HubSlot>,

    /// The client diagnostics ring (`nostromo.get_client_diagnostics`); `None`
    /// on a state that has no daemon behind it.
    pub client_diag: Option<Arc<crate::ipc::client_diag::ClientDiagStore>>,

    /// What the tunnel watcher does now (`nostromo.get_daemon_diagnostics`
    /// reports it as `env_access_watcher`: closed words only).
    pub env_watcher: Option<EnvWatcherStatusSource>,

    /// The plan tree (Lambert) this daemon serves. `None` everywhere but a
    /// primary `nostromd` that wired it, so every `lambert.*` tool answers
    /// `not_on_this_host` (`requires nostromd`). The daemon wiring is NS4.
    pub lambert: Option<Arc<crate::lambert_host::LambertHost>>,

    /// Where `mother.enqueue_job` records each job's plan file (Lambert's link
    /// source). `None` outside the daemon, so tests never write to `~/.nostromo`.
    pub plan_sources: Option<Arc<crate::mother::plan_sources::PlanSourceLedger>>,

    /// Live per-focus PR-under-review snapshots (W7 — D6).
    ///
    /// Read it through [`McpSharedState::pr_for`], never by indexing directly:
    /// resolving the tag in one place is what keeps "which PR does this
    /// request resolve against" from drifting between the ten sites that ask.
    pub perri_pr_rx: watch::Receiver<PrSnapshots>,

    /// The sender behind [`Self::perri_pr_rx`], when this process owns it.
    ///
    /// `Some` for a test-constructed state (so [`Self::set_pr_for`] can
    /// publish, and so `changed()` doesn't fire instantly on a dropped
    /// sender); `None` in the daemon, where the PR source owns the sender and
    /// nothing else may publish.
    perri_pr_tx: Option<Arc<watch::Sender<PrSnapshots>>>,

    /// Live Fred mailbox snapshot.
    pub fred_mailbox_rx: watch::Receiver<Option<MailboxSnapshot>>,

    /// Live Fred calendar snapshot.
    pub fred_calendar_rx: watch::Receiver<Option<CalendarSnapshot>>,

    /// The Fred wake flags the frame builder last used (see
    /// [`crate::data::fred_needs_you::daemon_wake_flags`]).
    pub fred_waking: crate::data::fred_needs_you::SharedWakeFlags,

    /// Live Teri todos snapshot.
    pub teri_todos_rx: watch::Receiver<Option<TeriTodosSnapshot>>,

    /// Huey's handle; `None` when Huey is off or outside the daemon.
    pub huey: Option<crate::huey::HueyHandle>,

    /// Bumped on every Huey state change (parked when Huey is off).
    pub huey_rx: watch::Receiver<crate::huey::HueyView>,

    /// The daemon's work hub (todos, repo docs, Jira, Sentry), behind
    /// `teri.list_work_items` / `teri.get_work_item`. `None` outside the daemon.
    pub work_hub: Option<Arc<WorkHub>>,

    /// Which switchable built-in agents the daemon runs. Disabled agents'
    /// tools, views and pane sources are hidden. `all()` outside the daemon.
    pub enabled_agents: crate::agents::EnabledAgents,

    // ── event-mirrored receivers (Phase 2) ────────────────────────────────────
    // These wrap daemon-fed data (Mother jobs/status, rate limits, posture)
    // in watch channels so MCP tool handlers can read them without an event loop.
    /// Mirror of the most recent Mother jobs feed.
    pub mother_jobs_rx: watch::Receiver<Vec<MotherJob>>,

    /// Whether `mother_jobs_rx` can be trusted (loading / fresh / stale / error).
    /// Stays `Loading` outside the daemon, where nothing publishes it.
    pub mother_source_rx: watch::Receiver<MotherSourceState>,

    /// The daemon's job feed, when this process owns one. Mutating tools publish
    /// through it so their effect is visible to readers without waiting for the
    /// next poll.
    pub mother_feed: Option<JobsFeed>,

    /// Mirror of the most recent Mother statusline.
    pub mother_status_rx: watch::Receiver<Option<MotherStatus>>,

    /// Mirror of the most recent rate limits.
    pub rate_limits_rx: watch::Receiver<Option<RateLimits>>,

    /// Mirror of the most recent budget posture.
    pub budget_posture_rx: watch::Receiver<Option<BudgetPosture>>,

    /// On-demand MCP tool-dispatch latency store (see [`crate::mcp::tool_stats`]).
    ///
    /// Shared across every connection because `McpSharedState` is
    /// `Arc`-cheap-clone. Created once per MCP server (inside `new`, not as a
    /// constructor parameter — `new` already has ten arguments and is
    /// `#[allow(clippy::too_many_arguments)]`), so for the `nostromd`-hosted
    /// server its uptime is effectively daemon uptime.
    pub tool_stats: Arc<ToolStats>,

    /// Live `nostromo-mcp-bridge` connections per pty id.
    pub bridges: Arc<crate::mcp::BridgeRegistry>,

    /// Waits before each attempt to bring a lost bridge back (see
    /// [`McpSharedState::bridge_closed`]). [`BRIDGE_HEAL_DELAYS`] by default;
    /// tests shorten them.
    pub bridge_heal_delays: Arc<[std::time::Duration]>,

    /// Who is on the other end of the connection this state serves: set per
    /// connection by the MCP server (`serve_connection`), unknown otherwise. The
    /// audit's only record of the sender of a call that claims a focus.
    pub caller: crate::terminal::offers::OfferCaller,
}

/// When a session's last bridge goes away, the daemon asks the session's CLI
/// to reconnect its `nostromo` MCP server after each of these waits, stopping
/// as soon as a bridge is back, the session is gone, or the list runs out.
/// The first wait rides out a bridge that is reconnecting by itself (a daemon
/// restart); the bridge only exits when its CLI closes its stdin, and Claude
/// Code never respawns it on its own.
pub const BRIDGE_HEAL_DELAYS: [std::time::Duration; 3] = [
    std::time::Duration::from_secs(15),
    std::time::Duration::from_secs(60),
    std::time::Duration::from_secs(300),
];

impl McpSharedState {
    /// Construct with all required watch receivers.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        perri_queue_rx: watch::Receiver<Option<PrQueueSnapshot>>,
        perri_pr_rx: watch::Receiver<PrSnapshots>,
        fred_mailbox_rx: watch::Receiver<Option<MailboxSnapshot>>,
        fred_calendar_rx: watch::Receiver<Option<CalendarSnapshot>>,
        teri_todos_rx: watch::Receiver<Option<TeriTodosSnapshot>>,
        mother_jobs_rx: watch::Receiver<Vec<MotherJob>>,
        mother_status_rx: watch::Receiver<Option<MotherStatus>>,
        rate_limits_rx: watch::Receiver<Option<RateLimits>>,
        budget_posture_rx: watch::Receiver<Option<BudgetPosture>>,
    ) -> Self {
        Self {
            daemon: None,
            views_meta: Arc::new(RwLock::new(Vec::new())),
            ptys: Arc::new(RwLock::new(HashMap::new())),
            perri_queue_rx,
            keep_awake: None,
            device_hub: None,
            client_diag: None,
            env_watcher: None,
            lambert: None,
            plan_sources: None,
            perri_pr_rx,
            perri_pr_tx: None,
            fred_mailbox_rx,
            fred_calendar_rx,
            fred_waking: Default::default(),
            teri_todos_rx,
            huey: None,
            huey_rx: watch::channel(crate::huey::HueyView::default()).1,
            work_hub: None,
            enabled_agents: crate::agents::EnabledAgents::all(),
            mother_jobs_rx,
            mother_source_rx: watch::channel(MotherSourceState::Loading).1,
            mother_feed: None,
            mother_status_rx,
            rate_limits_rx,
            budget_posture_rx,
            tool_stats: Arc::new(ToolStats::new()),
            bridges: Arc::new(crate::mcp::BridgeRegistry::default()),
            bridge_heal_delays: Arc::new(BRIDGE_HEAL_DELAYS),
            caller: crate::terminal::offers::OfferCaller::unknown(),
        }
    }

    /// A bridge connection for `pty_id` opened. When it brings back a pty whose last
    /// bridge was lost, the app is told its tools are online again. The first bridge a
    /// pty ever has is not announced: the app holds no "offline" for it to clear, and
    /// learns the state on attach.
    pub fn bridge_opened(&self, pty_id: &str) {
        let was_lost = self.bridges.connected(pty_id) == Some(false);
        if self.bridges.open(pty_id) && was_lost {
            self.announce_bridge(pty_id, true);
        }
    }

    /// A bridge connection for `pty_id` closed. When it was the last one, the
    /// app is told the pty's tools are offline, and (in the daemon) a task
    /// starts that asks the session to reconnect them: see [`Self::heal_bridge`].
    pub fn bridge_closed(&self, pty_id: &str) {
        if self.bridges.close(pty_id) {
            self.announce_bridge(pty_id, false);
            if self.daemon.is_some() {
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    let state = self.clone();
                    let pty_id = pty_id.to_owned();
                    rt.spawn(async move { state.heal_bridge(pty_id).await });
                }
            }
        }
    }

    /// Bring a lost bridge back: after each of [`Self::bridge_heal_delays`],
    /// if `pty_id` still has no bridge, ask its session's CLI to reconnect the
    /// `nostromo` MCP server (`mcp_reconnect`). Stops when a bridge is back,
    /// when a later loss has started its own attempt (the connect count
    /// moved), when the session is not running, or when the waits run out.
    /// Resolves to the number of reconnect requests sent.
    pub async fn heal_bridge(&self, pty_id: String) -> usize {
        let Some(daemon) = &self.daemon else {
            return 0;
        };
        let episode = self.bridges.reconnects(&pty_id);
        let still_lost = |state: &Self| {
            state.bridges.live(&pty_id) == 0 && state.bridges.reconnects(&pty_id) == episode
        };
        let mut sent = 0;
        for (attempt, delay) in self.bridge_heal_delays.iter().enumerate() {
            tokio::time::sleep(*delay).await;
            if !still_lost(self) {
                return sent;
            }
            let reconnect = daemon
                .session_mgr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .reconnect_tools(&pty_id);
            sent += 1;
            match reconnect.await {
                Ok(()) => tracing::info!(
                    pty = %pty_id,
                    attempt = attempt + 1,
                    "nostromo tools lost: asked the session to reconnect them"
                ),
                Err(reason)
                    if crate::ipc::session_manager::tools_reconnect_session_gone(&reason) =>
                {
                    return sent;
                }
                Err(reason) => tracing::warn!(
                    pty = %pty_id,
                    attempt = attempt + 1,
                    %reason,
                    "nostromo tools lost: the reconnect request failed"
                ),
            }
        }
        if still_lost(self) {
            tracing::warn!(pty = %pty_id, "nostromo tools lost: still offline after every reconnect attempt");
        }
        sent
    }

    fn announce_bridge(&self, pty_id: &str, connected: bool) {
        if let Some(daemon) = &self.daemon {
            let _ = daemon
                .broadcast_tx
                .send(crate::ipc::protocol::ServerMsg::SessionBridge {
                    tag: pty_id.to_owned(),
                    connected,
                    host: None,
                });
        }
    }

    /// The PR under review **for `tag`** (W7 — D3).
    ///
    /// `None` when the caller named no focus, or when that focus has no PR
    /// under review. Both mean the same thing to every caller: resolve against
    /// the working tree, render the no-PR placeholder — never fall through to
    /// some other focus's PR. Falling through is the recorded 2026-09-04
    /// incident, where focus A's file request resolved against focus B's
    /// revision and came back `unknown_path`.
    pub fn pr_for(&self, tag: Option<&str>) -> Option<Arc<PrSnapshot>> {
        let tag = tag?;
        self.perri_pr_rx.borrow().get(tag).cloned()
    }

    /// Every focus with a PR under review, as `(tag, snapshot)` pairs.
    /// Backs `perri.get_state`'s `other_focuses` — the fleet-level read the
    /// singleton used to give for free.
    pub fn all_prs(&self) -> Vec<(String, Arc<PrSnapshot>)> {
        let mut out: Vec<(String, Arc<PrSnapshot>)> = self
            .perri_pr_rx
            .borrow()
            .iter()
            .map(|(tag, snap)| (tag.clone(), Arc::clone(snap)))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Publish `snap` as `tag`'s PR under review.
    ///
    /// **Test-only.** In the daemon the PR source owns the channel and this
    /// panics, which is the point: a second publisher would reintroduce the
    /// exact ambiguity about who decides what a focus is reviewing that this
    /// wedge removes. It exists so the (many) test sites that used to swap a
    /// whole `watch::Receiver` in can express what they mean in one line.
    pub fn set_pr_for(&self, tag: &str, snap: PrSnapshot) {
        self.publish(|map| {
            map.insert(tag.to_owned(), Arc::new(snap));
        });
    }

    /// Remove `tag`'s PR under review. Test-only, same contract as
    /// [`Self::set_pr_for`].
    pub fn clear_pr_for(&self, tag: &str) {
        self.publish(|map| {
            map.remove(tag);
        });
    }

    fn publish(&self, edit: impl FnOnce(&mut HashMap<String, Arc<PrSnapshot>>)) {
        let tx = self.perri_pr_tx.as_ref().expect(
            "set_pr_for/clear_pr_for is test-only; the daemon's PR source owns the channel",
        );
        let mut map: HashMap<String, Arc<PrSnapshot>> = (**self.perri_pr_rx.borrow()).clone();
        edit(&mut map);
        let _ = tx.send(Arc::new(map));
    }

    /// Register a spawned PTY.
    pub async fn register_pty(&self, nostromo_pty_id: String, identity: PtyIdentity) {
        self.ptys.write().await.insert(nostromo_pty_id, identity);
    }

    /// Deregister a PTY (called on PTY drop).
    pub async fn deregister_pty(&self, nostromo_pty_id: &str) {
        self.ptys.write().await.remove(nostromo_pty_id);
    }

    /// Construct a minimal `McpSharedState` suitable for unit/integration tests.
    ///
    /// All watch channels are initialised with empty/`None` values.  Tests can
    /// override individual receivers via `watch::channel(...)` before constructing
    /// the state through `Self::new`.
    ///
    /// This is intentionally not `#[cfg(test)]` — integration tests in the
    /// `tests/` directory are compiled as separate crates and need access to it
    /// without `--cfg test` in scope.
    pub fn for_test() -> Self {
        let (_, perri_queue_rx) = watch::channel(None);
        let (perri_pr_tx, perri_pr_rx) = watch::channel(no_prs());
        let (_, fred_mailbox_rx) = watch::channel(None);
        let (_, fred_calendar_rx) = watch::channel(None);
        let (_, teri_todos_rx) = watch::channel(None);
        let (_, mother_jobs_rx) = watch::channel(vec![]);
        let (_, mother_status_rx) = watch::channel(None);
        let (_, rate_limits_rx) = watch::channel(None);
        let (_, budget_posture_rx) = watch::channel(None);
        let mut state = Self::new(
            perri_queue_rx,
            perri_pr_rx,
            fred_mailbox_rx,
            fred_calendar_rx,
            teri_todos_rx,
            mother_jobs_rx,
            mother_status_rx,
            rate_limits_rx,
            budget_posture_rx,
        );
        state.perri_pr_tx = Some(Arc::new(perri_pr_tx));
        state
    }

    /// Whether a pane source is both a known source and served by an enabled agent.
    pub fn source_available(&self, source: &str) -> bool {
        crate::mcp::tools::apply_layout::source_is_known(source)
            && self.enabled_agents.allows_source(source)
    }

    /// Construct an `McpSharedState` for an MCP server hosted inside `nostromd`,
    /// wiring in the daemon's live data sources so MCP tools like
    /// `perri.list_pr_queue` and `mother.list_jobs` return real data.
    pub fn for_daemon(daemon: DaemonMcpBackend) -> Self {
        let mut state = Self::for_test();
        state.daemon = Some(daemon);
        state
    }

    /// Variant of [`for_daemon`] that accepts the real watch receivers from the
    /// daemon's background sources, so `perri.list_pr_queue`, `teri.list_todos`,
    /// `fred.get_state`, `mother.list_jobs`, etc. return live data instead of
    /// the empty stubs from `for_test`.
    pub fn for_daemon_with_sources(daemon: DaemonMcpBackend, sources: DaemonSources) -> Self {
        let mut state = Self::for_test();
        state.daemon = Some(daemon);
        state.perri_queue_rx = sources.perri_queue_rx;
        state.perri_pr_rx = sources.perri_pr_rx;
        // The PR source owns the real sender; drop the test one so nothing in
        // the daemon can publish a snapshot behind the source's back.
        state.perri_pr_tx = None;
        state.mother_jobs_rx = sources.mother.jobs_rx();
        state.mother_source_rx = sources.mother.source_rx();
        state.mother_feed = Some(sources.mother);
        state.fred_mailbox_rx = sources.fred_mailbox_rx;
        state.fred_calendar_rx = sources.fred_calendar_rx;
        state.fred_waking = crate::data::fred_needs_you::daemon_wake_flags();
        state.teri_todos_rx = sources.teri_todos_rx;
        state.work_hub = sources.work_hub;
        state.huey = sources.huey;
        state.huey_rx = sources.huey_rx;
        state.enabled_agents = sources.enabled_agents;
        state
    }
}

/// The live watch receivers a daemon-hosted MCP server reads from.
///
/// A struct rather than positional arguments so a new source doesn't grow
/// `for_daemon_with_sources`' argument list. Mother status and rate limits
/// have no daemon source: `mother.get_status` derives from `mother_jobs_rx`.
pub struct DaemonSources {
    pub perri_queue_rx: watch::Receiver<Option<PrQueueSnapshot>>,
    pub perri_pr_rx: watch::Receiver<PrSnapshots>,
    /// The job feed: the poller publishes into it, the MCP mutators publish
    /// through it after each mutation, and the readers subscribe to it.
    pub mother: JobsFeed,
    pub fred_mailbox_rx: watch::Receiver<Option<MailboxSnapshot>>,
    pub fred_calendar_rx: watch::Receiver<Option<CalendarSnapshot>>,
    pub teri_todos_rx: watch::Receiver<Option<TeriTodosSnapshot>>,
    /// The work hub behind `teri.list_work_items`; `None` leaves those tools unavailable.
    pub work_hub: Option<Arc<WorkHub>>,
    pub huey: Option<crate::huey::HueyHandle>,
    pub huey_rx: watch::Receiver<crate::huey::HueyView>,
    /// Which switchable built-in agents the daemon runs.
    pub enabled_agents: crate::agents::EnabledAgents,
}
