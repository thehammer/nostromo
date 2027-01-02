//! Daemon-side IPC server.
//!
//! Accepts Unix socket connections, performs the `Hello`/`Welcome` handshake,
//! fans out broadcast `ServerMsg`s to subscribed clients, **and** handles
//! incoming session commands from each client.
//!
//! ## Architecture
//!
//! Each connected client runs in its own `handle_client` task.  The task
//! maintains a three-way `tokio::select!`:
//!
//! 1. **Broadcast** — activity / Mother events → write to socket.
//! 2. **Targeted** — session output / control messages aimed at this client.
//! 3. **Socket reads** — incoming `ClientMsg`.
//!
//! The targeted channel is registered with the session manager's
//! client-sender registry on connect and removed on disconnect.

use std::collections::{BTreeMap, HashSet};
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, UnixListener};
use tokio::sync::{broadcast, mpsc, watch, Notify};
use tracing::{debug, info, warn};
use uuid::Uuid;

use super::{
    codec::{read_frame, write_frame},
    decisions::{AnswerOutcome, DecisionRegistry},
    device_hub::{DeviceHub, Dispatched, HubCell, HubSlot},
    devices::SatelliteInfo,
    peer::{
        may_receive, outbound, refuse_for_network, satellite_allowed, withheld_msg,
        withheld_msg_for, within_work_send, without_slack_rows, PeerTrust, SensitiveTags,
        Transport,
    },
    peer_verify::{
        claim_diagnostic, classify_peer, still_same_operator, PeerInfo, PeerVerifier,
        MAC_APP_CLIENT_KIND,
    },
    protocol::{
        ActivityStreamWire, ClaudeLoginActionKind, ClientMsg, GapReason, HelloRole,
        HostUnavailableReason, MotherActionKind, QueueResultCode, QueueReturnedEntry, ServerMsg,
        SessionAction, Topic, TrackerEditError, FEATURE_AUTHORED_PRS, FEATURE_AUTHORED_PRS_ACK,
        FEATURE_AUTHORED_PRS_CONFLICTS, FEATURE_AUTHORED_PRS_MERGE,
        FEATURE_AUTHORED_PRS_MERGE_QUEUE, FEATURE_AUTHORED_PRS_NOTIFY, FEATURE_AUTHORED_PRS_PERRI,
        FEATURE_COMMAND_OFFERS, FEATURE_CONVERSATION_HISTORY, FEATURE_DEVICE_APPROVALS,
        FEATURE_DEVICE_READ_SAFE, FEATURE_FOCUS_ACTIVITY, FEATURE_LOGIN, FEATURE_MERGED_TURNS,
        FEATURE_RUN_COMMAND, FEATURE_SESSION_MCP, FEATURE_SESSION_QUEUE, FEATURE_SLASH_COMMANDS,
        FEATURE_STANDUP, FEATURE_STANDUP_SEND, FEATURE_TERMINAL_STAGING_ONLY,
        FEATURE_TRACKER_ACK_DROPPED, FEATURE_TRACKER_CONFLICT_IDS, FEATURE_TRACKER_EDIT,
        MAX_FRAME_LEN, MIN_CLIENT_VERSION, PROTOCOL_VERSION,
    },
    router::{client_host, Routed},
    seq::{
        self, encode_with_seq, DropLog, HubSubscription, Replay, ReplayView, SeqHub, Stamped,
        CLIENT_QUEUE_CAP, CLIENT_QUEUE_RESUME_BELOW, FEATURE_SEQ, RESUME_BUDGET_LOCAL,
        RESUME_BUDGET_NETWORK,
    },
    session_manager::{
        AppLabel, ModelRequestOutcome, QueueVerb, ResendTrigger, SessionManager, SwitchRequest,
    },
    uplink_wire::UplinkFrame,
};
use crate::approvals::broker::ApprovalBroker;
use crate::approvals::wire::{AnswerRefusal, RefusalChannel};
use crate::data::authored_prs::merge::MergeDone;
use crate::data::authored_prs::wire::AuthoredPrResult;
use crate::data::fred_write_consent::{fred_write_consent_service, FredArchiveConsentAction};
use crate::data::work::{
    fred_detail_service, work_service, SendOutcome, SendRequest, SourceState, WorkError, WorkResult,
};
use crate::ipc::changes_device::ChangesGate;
use crate::ipc::device_read::{conversation_read_tag, device_read_decision, ReadHost, ReadRefusal};
use crate::ipc::device_sharing::{MarkCode, MarkReason};
use crate::ipc::fred_archive_verbs::{self, FredArchiveOp, FredArchiveRequest};
use crate::terminal::{
    self, access, audit::RefusalChannel as TerminalRefusalChannel, OperatorCap, TerminalManager,
};

/// The answer to every retired `ClientMsg::Pty*` verb.
const PTY_HOST_REMOVED: &str =
    "pty_host_removed: the daemon no longer hosts PTYs (the Rust TUI was removed)";

/// The refusal a `DecisionAnswer` from anyone but the verified Mac app gets.
const NOT_OPERATOR_APP: &str = "not_operator_app: only the verified Nostromo app may answer";

/// The reply to a conversation-history request from any peer but the verified app.
const NOT_OPERATOR_APP_CONVERSATIONS: &str =
    "conversation history is available to the Nostromo app only";

/// What a local peer that is not the operator app is told when it tries to
/// use the keep-awake switch.
const NOT_OPERATOR_APP_KEEP_AWAKE: &str =
    "not_operator_app: only the verified Nostromo app may change keep-awake";

/// What a local peer that is not the operator app is told when it tries to
/// change a Mother notice switch.
const NOT_OPERATOR_APP_NOTICES: &str =
    "not_operator_app: only the verified Nostromo app may change Mother notice settings";

/// The optional capability advertised in `Welcome.features`: this daemon serves
/// the `work` topic and its frames.
const FEATURE_WORK: &str = "work";

/// The optional capability advertised in `Welcome.features`: this daemon serves
/// the `model` topic (model switching frames).
const FEATURE_MODEL: &str = "model";

/// The optional capability advertised in `Welcome.features`: this daemon sends
/// `session_tasks` and `session_task_detail` (the background activity panel).
/// Clients use it to decide whether to show the panel's chip.
const FEATURE_TASKS: &str = "tasks";

/// The optional capability advertised in `Welcome.features`: this daemon can hold
/// a permission request for the Mac app and takes its answer (`approval_*`).
const FEATURE_APPROVALS: &str = "approvals_v1";

/// The refusal a `ClaudeLoginAction` from anyone but the verified Mac app gets. No content.
const NOT_OPERATOR_APP_LOGIN: &str =
    "not_operator_app: only the verified Nostromo app may resend or discard a held message";

/// The refusal a `PaneAction` from anyone but the verified Mac app gets. No content.
const NOT_OPERATOR_APP_PANE_ACTION: &str =
    "not_operator_app: only the verified Nostromo app may act on a document pane";

/// What `SessionAnswerPermission` is answered with, from every peer.
const ANSWER_PERMISSION_SUPERSEDED: &str =
    "session_answer_permission is superseded by approval_answer";

/// Latest broadcast frame per retain key (see [`retain_key`]), replayed to a
/// local client that subscribes after the frame was sent.
pub(super) type RetainedCache = Arc<Mutex<BTreeMap<String, ServerMsg>>>;

/// The ids of the Mother jobs that, in the latest job list the daemon broadcast, are held with an
/// open structured decision. Only an id is kept, never job content.
pub(super) type HeldMotherJobs = Arc<Mutex<HashSet<String>>>;

/// How long an operator connection's terminal input and resizes go without
/// a fresh look at the peer (open, attach, close and restart always get one).
const TERMINAL_RECHECK: std::time::Duration = std::time::Duration::from_secs(5);

/// What a client is told when it sends a `PerriAction` while Perri is switched off.
const PERRI_DISABLED: &str =
    "Perri is disabled in this daemon's config ([agents.perri] enabled = false).";

/// What a local peer that is not the operator's app is told when it tries to answer a held job.
const MOTHER_HOLD_NEEDS_OPERATOR: &str =
    "This Mother hold needs the operator's choice in Nostromo's Mother panel.";

/// The optional capabilities the WebSocket transport and device pairing add to
/// `Welcome.features` (on every transport).
pub(super) use super::ws::{
    FEATURE_DEVICES, FEATURE_HOSTS, FEATURE_PAIR, FEATURE_UPLINK, FEATURE_WS,
};

/// Handle to the running IPC server.  Drop to shut down.
pub struct Server {
    socket_path: PathBuf,
    /// Where producers send frames. Each is numbered by the sequencer task and
    /// reaches clients through [`Server::seq`], not from here.
    pub tx: broadcast::Sender<ServerMsg>,
    seq: Arc<SeqHub>,
    retained: RetainedCache,
    held_mother_jobs: HeldMotherJobs,
    /// Bumped when the retained cache lagged and must be repopulated; the
    /// pollers that own retained frames (`fred`, `teri`) re-publish on it.
    republish: tokio::sync::watch::Sender<u64>,
    /// Daemon-owned terminal panes, shared by both transports.
    terminals: Arc<Mutex<TerminalManager>>,
    /// The device registry and pairing table, once the daemon installs them
    /// (see [`Server::bind_ws`]); empty on a daemon with no WebSocket listener.
    hub: HubSlot,
    /// The daemon's sensitive-tag registry, handed to the push engine so that
    /// `PushDetail` never returns text for a sensitive focus (W16).
    sensitive: SensitiveTags,
    /// `config.toml`, handed to the uplink (see [`Server::set_uplink_config_path`]).
    uplink_config_path: std::sync::OnceLock<PathBuf>,
    /// The name and PHI list the primary answers its own sessions' decisions
    /// under (see [`Server::set_primary_decisions_scope`]).
    primary_decisions_scope: std::sync::OnceLock<(String, Vec<String>)>,
    /// What a satellite's uplink needs to answer a Show (agent visuals; see
    /// [`Server::set_uplink_visuals`]).
    uplink_visuals: std::sync::OnceLock<super::uplink::UplinkVisuals>,
    /// This daemon's part of Changes (`ipc::changes_device`).
    changes: Arc<super::changes_device::ChangesCell>,
    /// The WebSocket listener's session manager: the focuses a primary's
    /// frame judges owners by.
    ws_sessions: std::sync::OnceLock<Arc<Mutex<SessionManager>>>,
    /// The primary's frame publisher is running.
    changes_publisher: std::sync::OnceLock<()>,
}

impl Server {
    /// Bind a `UnixListener` at `socket_path`.
    ///
    /// `session_mgr` is shared with every client handler for persistent-session
    /// command routing.
    ///
    /// `perri_state_dir` is forwarded to the `PerriAction` handler so the
    /// `"approve"` arm can write the Phase 1 approval signal (approvals.jsonl +
    /// queue.dirty) for instant queue suppression.
    ///
    /// `decisions` is the shared decision-modal registry (W6) — also handed to
    /// `DaemonMcpBackend` so `nostromo.ask_decision` and this IPC layer share
    /// one source of truth for outstanding requests and `Topic::Decision`
    /// subscribers.
    ///
    /// `verifier` resolves the process behind each Unix connection, and
    /// `qa_mode` (`NOSTROMO_QA_DAEMON=1`) also accepts the QA instance's bundle
    /// id; together with the `Hello` they decide whether a connection is the
    /// operator app (see [`classify_peer`]).
    ///
    /// `terminals` owns the terminal panes; it is given this server's
    /// broadcast channel, and only an operator-app connection gets the
    /// `OperatorCap` its verbs need.
    #[allow(clippy::too_many_arguments)]
    pub fn bind(
        socket_path: &Path,
        session_mgr: Arc<Mutex<SessionManager>>,
        perri_state_dir: PathBuf,
        decisions: Arc<Mutex<DecisionRegistry>>,
        verifier: Arc<dyn PeerVerifier>,
        qa_mode: bool,
        terminals: Arc<Mutex<TerminalManager>>,
    ) -> Result<Self> {
        // Remove stale socket file so bind doesn't fail.
        let _ = std::fs::remove_file(socket_path);

        if let Some(parent) = socket_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let listener = UnixListener::bind(socket_path)?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))?;
        }

        let (tx, _) = broadcast::channel::<ServerMsg>(512);
        let tx_clone = tx.clone();
        let path = socket_path.to_path_buf();

        // The approval broker, if the daemon has one, broadcasts its frames on this channel.
        if let Some(broker) = session_mgr.lock().unwrap().approvals() {
            broker.configure_broadcast(tx.clone());
        }

        // Likewise the Claude sign-in coordinator, which tells clients which sessions wait.
        if let Some(login) = session_mgr.lock().unwrap().login() {
            login.configure_broadcast(tx.clone());
        }

        // And the terminal manager (layout, pane content and terminal metadata).
        lock_terminals(&terminals).configure_broadcast(tx.clone());
        // Agent follow delivers terminal output into the sessions' conversations.
        terminal::follow::FollowManager::install_with_sessions(&terminals, &session_mgr);

        // Every frame a producer sends is numbered (and kept for replay) by one
        // task before the connections see it.
        let sensitive = session_mgr.lock().unwrap().sensitive_tags();
        let seq = SeqHub::new(sensitive.clone());
        seq::spawn_sequencer(Arc::clone(&seq), tx.subscribe());

        // Subscribe before returning so no broadcast sent after `bind` can be missed.
        let retained: RetainedCache = Arc::new(Mutex::new(BTreeMap::new()));
        let (republish, _) = tokio::sync::watch::channel(0u64);
        tokio::spawn(retain_broadcasts(
            tx.subscribe(),
            Arc::clone(&retained),
            republish.clone(),
            tx.clone(),
        ));
        let held_mother_jobs: HeldMotherJobs = Arc::new(Mutex::new(HashSet::new()));
        tokio::spawn(track_held_mother_jobs(
            tx.subscribe(),
            Arc::clone(&held_mother_jobs),
        ));

        let retained_for_loop = Arc::clone(&retained);
        let held_for_loop = Arc::clone(&held_mother_jobs);
        let unix_peers = UnixPeers { verifier, qa_mode };
        let terminals_for_loop = Arc::clone(&terminals);
        let seq_for_loop = Arc::clone(&seq);
        let hub: HubSlot = Arc::new(HubCell::default());
        let sharing =
            super::sharing_hub::SharingHub::new(sensitive.clone(), Arc::clone(&session_mgr));
        {
            let hub = Arc::clone(&hub);
            sharing.spawn_pusher(move || hub.relay().cloned());
        }
        let _ = hub.set_sharing(sharing);
        let hub_for_loop = Arc::clone(&hub);
        tokio::spawn(async move {
            if let Err(e) = accept_loop(
                listener,
                unix_peers,
                tx_clone,
                session_mgr,
                perri_state_dir,
                decisions,
                retained_for_loop,
                held_for_loop,
                terminals_for_loop,
                hub_for_loop,
                seq_for_loop,
            )
            .await
            {
                warn!("IPC accept loop exited: {e:#}");
            }
        });

        info!(socket = %socket_path.display(), "IPC server listening");

        Ok(Self {
            socket_path: path,
            tx,
            seq,
            retained,
            held_mother_jobs,
            republish,
            terminals,
            hub,
            sensitive,
            uplink_config_path: std::sync::OnceLock::new(),
            primary_decisions_scope: std::sync::OnceLock::new(),
            uplink_visuals: std::sync::OnceLock::new(),
            changes: Arc::default(),
            ws_sessions: std::sync::OnceLock::new(),
            changes_publisher: std::sync::OnceLock::new(),
        })
    }

    /// A receiver that changes whenever the retained-frame cache lagged and
    /// every source that owns a retained frame should publish its current
    /// state again. Pollers `select!` on `changed()` next to their own source.
    pub fn subscribe_republish(&self) -> tokio::sync::watch::Receiver<u64> {
        self.republish.subscribe()
    }

    /// The numbering and replay state behind this server's connections.
    pub fn seq(&self) -> &Arc<SeqHub> {
        &self.seq
    }

    /// Broadcast a message to all connected, subscribed clients.
    pub fn broadcast(&self, msg: ServerMsg) {
        let _ = self.tx.send(msg);
    }

    /// Attach a TCP listener that shares the same broadcast channel and
    /// session manager as the Unix socket listener.
    ///
    /// Both transports run the identical `handle_client` handshake loop, so iOS
    /// (and any other TCP peer) behaves exactly like the macOS TUI client.
    ///
    /// `perri_state_dir` and `decisions` are forwarded identically to
    /// [`Server::bind`].
    pub fn bind_tcp(
        &self,
        listener: TcpListener,
        session_mgr: Arc<Mutex<SessionManager>>,
        perri_state_dir: PathBuf,
        decisions: Arc<Mutex<DecisionRegistry>>,
    ) {
        let tx = self.tx.clone();
        let retained = Arc::clone(&self.retained);
        let held = Arc::clone(&self.held_mother_jobs);
        let terminals = Arc::clone(&self.terminals);
        let hub = Arc::clone(&self.hub);
        let seq = Arc::clone(&self.seq);
        tokio::spawn(async move {
            if let Err(e) = accept_loop_tcp(
                listener,
                tx,
                session_mgr,
                perri_state_dir,
                decisions,
                retained,
                held,
                terminals,
                hub,
                seq,
            )
            .await
            {
                warn!("TCP IPC accept loop exited: {e:#}");
            }
        });
    }

    /// Attach the WebSocket listener: the third transport, authenticated by a
    /// per-device bearer token (see [`super::ws`]). Installs `hub` so local
    /// clients can run the device-admin verbs, and so `Devices` frames are
    /// broadcast on this server's channel.
    pub fn bind_ws(
        &self,
        listener: TcpListener,
        hub: Arc<DeviceHub>,
        session_mgr: Arc<Mutex<SessionManager>>,
        perri_state_dir: PathBuf,
        decisions: Arc<Mutex<DecisionRegistry>>,
    ) {
        self.bind_ws_with_limits(
            listener,
            hub,
            session_mgr,
            perri_state_dir,
            decisions,
            super::ws::WsLimits::default(),
        );
    }

    /// [`Server::bind_ws`] with explicit connection limits (tests shorten them).
    pub fn bind_ws_with_limits(
        &self,
        listener: TcpListener,
        hub: Arc<DeviceHub>,
        session_mgr: Arc<Mutex<SessionManager>>,
        perri_state_dir: PathBuf,
        decisions: Arc<Mutex<DecisionRegistry>>,
        limits: super::ws::WsLimits,
    ) {
        hub.set_broadcast(self.tx.clone());
        self.install_primary_decisions(&hub, &session_mgr, &decisions);
        let _ = self.hub.set(Arc::clone(&hub));
        self.changes.set_hub(&hub);
        hub.set_changes(Arc::clone(&self.changes));
        let _ = self.ws_sessions.set(Arc::clone(&session_mgr));
        let shared = super::ws::WsShared {
            tx: self.tx.clone(),
            seq: Arc::clone(&self.seq),
            session_mgr,
            perri_state_dir,
            decisions,
            retained: Arc::clone(&self.retained),
            held_mother_jobs: Arc::clone(&self.held_mother_jobs),
            terminals: Arc::clone(&self.terminals),
            hub_slot: Arc::clone(&self.hub),
        };
        tokio::spawn(async move {
            if let Err(e) = super::ws::accept_loop_ws(listener, hub, shared, limits).await {
                warn!("WebSocket accept loop exited: {e:#}");
            }
        });
    }
}

impl Server {
    /// The PR engine has started (`source`), or the list is turned off
    /// (`None`). Call after [`Server::bind_ws`] on a primary or
    /// [`Server::bind_uplink`] on a satellite; until then no
    /// `changes_device_state` is published. `primary_is_work` is this Mac's
    /// own egress on a primary; a satellite's comes from its uplink setup.
    pub fn configure_changes(
        &self,
        source: Option<super::changes_device::ChangesSource>,
        primary_is_work: bool,
    ) {
        self.changes.configure(source, primary_is_work);
        // A satellite publishes from its uplink, under its own rules.
        let Some(session_mgr) = self.ws_sessions.get().cloned() else {
            return;
        };
        if self.hub.relay().is_some() || self.changes_publisher.set(()).is_err() {
            return;
        }
        let (host, phi_repos) = self.primary_scope();
        tokio::spawn(
            super::changes_device::Publisher {
                source: self.changes.subscribe_source(),
                live: self.changes.leases().subscribe(),
                tags: self.sensitive.clone(),
                phi_repos,
                share_transcripts: None,
                narrowed: false,
                focuses: Box::new(move || session_mgr.lock().unwrap().focus_registry()),
                work: primary_is_work,
                host: Some(host),
                local: true,
                tx: self.tx.clone(),
                republish: Some(self.subscribe_republish()),
            }
            .run(),
        );
    }

    /// The primary's name for itself and its protected repositories.
    fn primary_scope(&self) -> (String, Vec<String>) {
        self.primary_decisions_scope
            .get()
            .cloned()
            .unwrap_or_else(|| {
                (
                    super::chat_safe::local_host().to_string(),
                    crate::config::PushConfig::default().resolved_phi_repos(),
                )
            })
    }

    /// The name this primary answers to in a device's signed decision of its own
    /// session (what `Welcome.host` says) and the PHI repositories its decisions
    /// are held back for (`[push] phi_repos` after `phi_repos_exempt`). Call
    /// before [`Server::bind_ws`]; unset, the machine's host label and the
    /// built-in PHI list are used.
    pub fn set_primary_decisions_scope(&self, host: String, phi_repos: Vec<String>) {
        let _ = self.primary_decisions_scope.set((host, phi_repos));
    }

    /// Let the primary answer a decision its own sessions raised, for an
    /// accepted Act device, behind its own "Decisions from devices" switch, its
    /// sensitive tags and its PHI list. The same gate stamps the facts on the
    /// decision the registry broadcasts.
    fn install_primary_decisions(
        &self,
        hub: &Arc<DeviceHub>,
        session_mgr: &Arc<Mutex<SessionManager>>,
        decisions: &Arc<Mutex<DecisionRegistry>>,
    ) {
        use super::act::decide::DecisionsGate;
        let (host, phi_repos) = self.primary_scope();
        let switch = Arc::clone(self.hub.decisions());
        let sensitive = self.sensitive.clone();
        // The gate runs under the decision registry's lock, and the session
        // manager takes that lock while it holds its own: the gate must never
        // take the manager's. It reads a snapshot the manager refreshes on
        // every registry change (the satellite's gate reads its forwarder's).
        let snapshot = Arc::new(Mutex::new(super::uplink::PhiScope::new(phi_repos)));
        session_mgr
            .lock()
            .unwrap()
            .configure_registry_observer(Arc::new({
                let snapshot = Arc::clone(&snapshot);
                move |focuses| snapshot.lock().unwrap().refresh(focuses)
            }));
        let gate: super::act::primary::FocusDecisionsGate = Arc::new(move |tag: &str| {
            if !switch.enabled() {
                return DecisionsGate::SwitchedOff;
            }
            // A tag the registry does not hold cannot be classified: closed.
            if sensitive.tag_is_sensitive(tag) || !snapshot.lock().unwrap().tag_is_shareable(tag) {
                return DecisionsGate::FocusClosed;
            }
            DecisionsGate::Open
        });
        let facts_gate = Arc::clone(&gate);
        decisions
            .lock()
            .unwrap()
            .configure_device_gate(Arc::new(move |tag: &str| {
                facts_gate(tag) == DecisionsGate::Open
            }));
        hub.act_router()
            .install_local_decisions(super::act::primary::LocalDecisions {
                host: host.clone(),
                registry: Arc::clone(decisions),
                gate,
                perri_queue: Some(primary_perri_queue_apply(Arc::clone(session_mgr))),
            });
        if let Some(auto) = session_mgr.lock().unwrap().perri_auto() {
            super::perri_auto_verbs::install_on_primary(
                auto,
                host,
                hub.act_router(),
                self.tx.clone(),
            );
        }
    }

    /// Start the push engine (W13), on a primary that serves device pairing:
    /// it needs the device registry to tell a revoked phone from a live one.
    /// `false` when there is no registry or the engine cannot start (`[push]`
    /// disabled or without a usable `[push.apns]`); the reason is kept for
    /// `nostromo push status`. Call after [`Server::bind_ws`].
    pub fn start_push(&self, config: crate::push::ConfigSource, local_host: String) -> bool {
        let Some(hub) = self.hub.get().cloned() else {
            return false;
        };
        let registry = Arc::clone(hub.registry());
        let engine = match crate::push::PushEngine::start(config, local_host, Some(registry)) {
            Ok(engine) => engine,
            Err(off) => {
                if let Some(line) = off.line() {
                    warn!("{line}");
                }
                self.hub.set_push_off(off);
                return false;
            }
        };
        self.wire_push(&hub, engine)
    }

    /// [`Server::start_push`] over a given transport (tests): nothing reaches Apple.
    #[cfg(feature = "test-support")]
    pub fn start_push_with_sender(
        &self,
        config: crate::push::ConfigSource,
        local_host: String,
        transport: Arc<dyn crate::push::transport::PushTransport>,
    ) -> bool {
        let Some(hub) = self.hub.get().cloned() else {
            return false;
        };
        let registry = Arc::clone(hub.registry());
        let Some(engine) = crate::push::PushEngine::with_sender(
            config,
            local_host,
            Some(registry),
            transport,
            crate::push::SenderInfo::default(),
        ) else {
            return false;
        };
        self.wire_push(&hub, engine)
    }

    fn wire_push(
        &self,
        hub: &Arc<super::device_hub::DeviceHub>,
        engine: Arc<crate::push::PushEngine>,
    ) -> bool {
        // An approval is pushed to exactly the devices the router would deliver
        // its card to (device approvals slice 2).
        engine.set_approval_eligibility(Arc::new(super::device_hub::HubApprovalEligibility(
            Arc::downgrade(hub),
        )));
        // A changed waiting list reaches the device's open connections at once.
        let live = Arc::downgrade(hub);
        engine.set_device_sink(Arc::new(move |device_id, msg| {
            if let Some(hub) = live.upgrade() {
                hub.send_to_device(device_id, msg);
            }
        }));
        let retained = Arc::clone(&self.retained);
        let source: crate::push::RetainedSource =
            Arc::new(move || retained.lock().unwrap().values().cloned().collect());
        engine.set_sensitive_tags(self.sensitive.clone());
        engine.spawn(self.tx.subscribe(), Some(source));
        self.hub.set_push(engine).is_ok()
    }

    /// The Mac's "Approvals from devices" switch (off until configured).
    pub fn device_approvals(&self) -> &Arc<super::device_approvals::DeviceApprovalsSwitch> {
        self.hub.approvals()
    }

    /// The Mac's "Decisions from devices" switch (off until configured).
    pub fn device_decisions(&self) -> &Arc<super::device_decisions::DeviceDecisionsSwitch> {
        self.hub.decisions()
    }

    /// Every frame the retained cache holds now: what a (re)connecting peer
    /// may be replayed. A test seam (`tests/perri_device_privacy.rs`).
    #[doc(hidden)]
    pub fn retained_frames(&self) -> Vec<ServerMsg> {
        self.retained.lock().unwrap().values().cloned().collect()
    }

    /// The Mac's "Perri from devices" switch (off until configured).
    pub fn device_perri(&self) -> &Arc<super::device_perri::DevicePerriSwitch> {
        self.hub.perri()
    }

    /// This Mac's "New sessions from devices" switch.
    pub fn device_sessions(&self) -> &Arc<super::device_sessions::DeviceSessionsSwitch> {
        self.hub.sessions()
    }

    /// The client diagnostics ring (one per daemon, in memory).
    pub fn client_diag(&self) -> Arc<super::client_diag::ClientDiagStore> {
        Arc::clone(self.hub.client_diag())
    }

    /// The device-admin slot, so the daemon's diagnostics can read the relay's
    /// counters once it is wired.
    pub fn hub_slot(&self) -> HubSlot {
        Arc::clone(&self.hub)
    }

    /// The device-sharing verbs and state (for the daemon's start-up wiring).
    pub fn sharing(&self) -> Option<&Arc<super::sharing_hub::SharingHub>> {
        self.hub.sharing()
    }

    /// Whether this satellite's human has accepted `device_id` and the latest
    /// roster from the primary still lists the pinned key. `None` on a daemon
    /// that is not a personal satellite. (What slice 2 consults before it acts.)
    pub fn device_accepted(&self, device_id: &str) -> Option<super::act::AcceptedDevice> {
        self.hub.relay()?.is_accepted(device_id)
    }

    /// This satellite's device-action executor (`None` before the uplink
    /// starts and on a primary).
    pub fn act_executor(&self) -> Option<Arc<super::act::executor::ActExecutor>> {
        self.hub.relay()?.executor().cloned()
    }

    /// Move the clock the Act checks read forward by `by`, on this daemon's
    /// primary router and satellite executor alike (tests).
    pub fn advance_act_clock(&self, by: std::time::Duration) {
        if let Some(exec) = self.act_executor() {
            exec.clock().advance(by);
        }
        if let Some(h) = self.hub.get() {
            h.act_router().clock().advance(by);
        }
    }

    /// Start a satellite's uplink: dial `setup.uplink.url` with the token in
    /// `token_path`, publish this server's filtered broadcasts upstream and
    /// answer the reads the primary routes back. Local admin verbs are relayed
    /// through the same socket (see [`super::uplink::UplinkRelay`]).
    pub fn bind_uplink(
        &self,
        setup: crate::config::SatelliteSetup,
        tag_key_path: PathBuf,
        session_mgr: Arc<Mutex<SessionManager>>,
        perri_state_dir: PathBuf,
        decisions: Arc<Mutex<DecisionRegistry>>,
    ) {
        self.bind_uplink_with_timings(
            setup,
            tag_key_path,
            session_mgr,
            perri_state_dir,
            decisions,
            super::uplink::UplinkTimings::default(),
        );
    }

    /// The `config.toml` the satellite's uplink reads when a secured token
    /// meets a `ws://` config (to tell "restart" from "secure again"). Set
    /// before [`Self::bind_uplink`]; unset, it always says "restart".
    pub fn set_uplink_config_path(&self, path: PathBuf) {
        let _ = self.uplink_config_path.set(path);
    }

    /// The picture store, the `[uplink] share_pictures` switch and the flag
    /// the uplink raises while its primary lists `agent_visuals_v1` (the same
    /// flag `nostromo.show_picture` reads). Set before [`Self::bind_uplink`];
    /// unset, the satellite answers every Show `pictures_off` and never raises
    /// the flag.
    pub fn set_uplink_visuals(&self, visuals: super::uplink::UplinkVisuals) {
        let _ = self.uplink_visuals.set(visuals);
    }

    /// [`Self::bind_uplink`] with the uplink's deadlines set (tests use short ones).
    pub fn bind_uplink_with_timings(
        &self,
        setup: crate::config::SatelliteSetup,
        tag_key_path: PathBuf,
        session_mgr: Arc<Mutex<SessionManager>>,
        perri_state_dir: PathBuf,
        decisions: Arc<Mutex<DecisionRegistry>>,
        timings: super::uplink::UplinkTimings,
    ) {
        let dispatch = LocalDispatch {
            session_mgr: Arc::clone(&session_mgr),
            perri_state_dir,
            decisions,
            held_mother_jobs: Arc::clone(&self.held_mother_jobs),
            terminals: Arc::clone(&self.terminals),
            broadcast_tx: self.tx.clone(),
        };
        let relay = super::uplink::UplinkRelay::new(setup.uplink.device_admin);
        relay.use_approvals_switch(Arc::clone(self.hub.approvals()));
        relay.use_decisions_switch(Arc::clone(self.hub.decisions()));
        relay.use_perri_switch(Arc::clone(self.hub.perri()));
        relay.use_sessions_switch(Arc::clone(self.hub.sessions()));
        relay.use_changes(Arc::clone(&self.changes));
        relay.use_perri_tags(session_mgr.lock().unwrap().sensitive_tags());
        if let Some(runner) = session_mgr.lock().unwrap().perri_run() {
            relay.use_perri_runner(runner);
        }
        if let Some(auto) = session_mgr.lock().unwrap().perri_auto() {
            relay.use_perri_auto(auto);
        }
        // Every satellite takes acceptances: a work one only ever acts on a
        // decide (`act::executor`), but a device must be accepted on it first.
        {
            let path = super::act::acceptances::acceptances_path_beside(&tag_key_path);
            match super::act::acceptances::AcceptanceStore::load(&path) {
                Ok(store) => relay.enable_acceptances(store),
                Err(e) => warn!("device acceptances unavailable ({}): {e:#}", path.display()),
            }
        }
        let _ = self.hub.set_relay(Arc::clone(&relay));
        super::uplink::spawn(super::uplink::Env {
            setup,
            tag_key_path,
            tx: self.tx.clone(),
            sensitive: session_mgr.lock().unwrap().sensitive_tags(),
            dispatch,
            relay,
            timings,
            config_path: self.uplink_config_path.get().cloned(),
            visuals: self.uplink_visuals.get().cloned(),
        });
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

/// What a satellite needs to run a read the primary routed down its uplink,
/// as if a (network) client had sent it on a local socket.
#[derive(Clone)]
pub(super) struct LocalDispatch {
    session_mgr: Arc<Mutex<SessionManager>>,
    perri_state_dir: PathBuf,
    decisions: Arc<Mutex<DecisionRegistry>>,
    held_mother_jobs: HeldMotherJobs,
    terminals: Arc<Mutex<TerminalManager>>,
    broadcast_tx: broadcast::Sender<ServerMsg>,
}

impl LocalDispatch {
    /// What starting a focus needs.
    pub(super) fn focus_host(&self) -> crate::mcp::tools::create_focus::FocusHost {
        crate::mcp::tools::create_focus::FocusHost {
            session_mgr: Arc::clone(&self.session_mgr),
            broadcast_tx: self.broadcast_tx.clone(),
        }
    }

    /// The Perri queue's manual-state handle, when the queue runs here.
    pub(super) fn perri_queue_handle(
        &self,
    ) -> Option<crate::data::perri_curation::handle::HiddenStoreHandle> {
        self.session_mgr.lock().unwrap().perri_queue_handle()
    }

    /// Register `conn_key` as a network client whose targeted frames (and
    /// session fan-out) go to `tx`. A network client never closes a session's
    /// merge gate (it is attached through `attach_network`).
    pub(super) fn open_routed(&self, conn_key: &str, tx: &mpsc::UnboundedSender<ServerMsg>) {
        let mut mgr = self.session_mgr.lock().unwrap();
        mgr.client_sender_registry()
            .lock()
            .unwrap()
            .insert(conn_key.to_string(), tx.clone());
        mgr.set_client_merge_capable(conn_key, false);
    }

    /// Run a routed read under `PeerTrust::Routed`: exactly the refusals a TCP
    /// peer gets (FND-1), then the same handler a local client's read reaches.
    pub(super) fn run_routed(
        &self,
        msg: ClientMsg,
        conn_key: &str,
        tx: &mpsc::UnboundedSender<ServerMsg>,
    ) {
        // The routed read is a device's: it sees what the owner's devices may
        // see, so a shared session can be attached. Nothing else gets this view.
        let sensitive = self
            .session_mgr
            .lock()
            .unwrap()
            .sensitive_tags()
            .for_devices();
        handle_client_msg(
            msg,
            PeerTrust::Routed,
            None,
            None,
            &sensitive,
            conn_key,
            conn_key,
            &self.session_mgr,
            tx,
            &self.broadcast_tx,
            &self.perri_state_dir,
            &self.decisions,
            &self.held_mother_jobs,
            None,
            &self.terminals,
        );
    }

    /// A device's message (the executor's step 10): straight to the session
    /// manager, never through `handle_client_msg`.
    pub(super) fn act_send(
        &self,
        tag: &str,
        text: &str,
        images: &[String],
        image_sources: Vec<crate::ipc::act::images::ImageSource>,
        sender: crate::ipc::session_manager::DeviceSender,
        on_outcome: crate::ipc::session_manager::OutcomeHook,
    ) -> anyhow::Result<()> {
        self.session_mgr
            .lock()
            .unwrap()
            .send_device_message_with_images(tag, text, images, image_sources, sender, on_outcome)
            .map(|_| ())
    }

    /// A device's Stop: interrupt like the Mac's Stop, label the turn, and
    /// hand the typed messages it dropped back to every operator-app
    /// connection that watches the queue (`stopped_from_device`).
    pub(super) fn act_stop(
        &self,
        tag: &str,
        device_name: &str,
        turn_id: Option<&str>,
    ) -> anyhow::Result<super::act::executor::StopResult> {
        use crate::ipc::session_manager::InterruptOutcome;
        let mgr = &mut *self.session_mgr.lock().unwrap();
        let (outcome, dropped) = mgr.interrupt_from_device(tag, device_name, turn_id);
        mgr.return_to_operator_apps(tag, "stopped_from_device", dropped.typed);
        Ok(match outcome? {
            InterruptOutcome::Requested => super::act::executor::StopResult::Stopped,
            _ => super::act::executor::StopResult::NotRunning,
        })
    }

    /// Typed messages waiting in `tag`'s queue (read-only).
    pub(super) fn queued_typed_texts(&self, tag: &str) -> Vec<String> {
        self.session_mgr.lock().unwrap().queued_typed_texts(tag)
    }

    /// The approval requests held for a human on `tag` (read-only).
    pub(super) fn held_approvals(
        &self,
        tag: &str,
    ) -> Vec<crate::approvals::wire::ApprovalRequestWire> {
        self.broker()
            .map(|b| b.held_for_tag(tag))
            .unwrap_or_default()
    }

    /// How the held requests of `tag` recently ended.
    pub(super) fn recent_endings(&self, tag: &str) -> Vec<crate::approvals::broker::EndingSummary> {
        self.broker()
            .map(|b| b.recent_endings(tag))
            .unwrap_or_default()
    }

    /// The newest `max` turns of `tag`'s transcript.
    pub(super) fn recent_turns(&self, tag: &str, max: usize) -> Vec<crate::ipc::stream_json::Turn> {
        self.session_mgr
            .lock()
            .unwrap()
            .recent_turns_of(tag, max)
            .unwrap_or_default()
    }

    /// The questions-only answer from a device (never `ApprovalBroker::answer`).
    pub(super) fn answer_from_device(
        &self,
        tag: &str,
        tool_use_id: &str,
        answers: Vec<crate::approvals::wire::QuestionAnswer>,
        device_name: &str,
    ) -> crate::approvals::broker::DeviceAnswerResult {
        use crate::approvals::broker::DeviceAnswerResult;
        match self.broker() {
            Some(b) => b.answer_questions_from_device(tag, tool_use_id, answers, device_name),
            None => DeviceAnswerResult::NotFound,
        }
    }

    /// A device's signed Allow once / Deny (`ApprovalBroker::answer_from_device`).
    pub(super) fn approve_from_device(
        &self,
        req: &crate::approvals::broker::DeviceApprove<'_>,
    ) -> crate::approvals::broker::DeviceApproveResult {
        use crate::approvals::broker::DeviceApproveResult;
        match self.broker() {
            Some(b) => b.answer_from_device(req),
            None => DeviceApproveResult::NotPending,
        }
    }

    /// A device's signed answer to an open decision
    /// (`DecisionRegistry::answer_from_device`).
    pub(super) fn decide_from_device(
        &self,
        req: &super::act::decide::DeviceDecide<'_>,
        device_accepted: &dyn Fn() -> bool,
    ) -> super::act::decide::DeviceDecideResult {
        // The gate, and that the device is still accepted, are judged again
        // under the registry's lock, with the gate the registry stamps its
        // facts with (lock order: decisions, then the uplink's shared state or
        // the acceptances, as when it stamps).
        let mut registry = self.decisions.lock().unwrap();
        let gate = registry.device_gate();
        registry.answer_from_device_if(req, &|tag| {
            device_accepted() && gate.as_ref().is_some_and(|g| g(tag))
        })
    }

    /// Install the gate the decision registry stamps its facts with.
    pub(super) fn install_decision_gate(&self, gate: super::decisions::DeviceGate) {
        self.decisions.lock().unwrap().configure_device_gate(gate);
    }

    /// Record a refused approve in the approvals audit (closed facts only).
    pub(super) fn record_device_refusal(
        &self,
        tag: &str,
        card_id: &str,
        device_id: &str,
        reason: &str,
    ) {
        if let Some(b) = self.broker() {
            b.record_device_refusal(tag, card_id, device_id, reason);
        }
    }

    fn broker(&self) -> Option<ApprovalBroker> {
        self.session_mgr.lock().unwrap().approvals().cloned()
    }

    /// The asking agent of `tag` from the fixed set, and its project path (read
    /// locally, never sent): see `SessionManager::decision_focus_facts`.
    pub(super) fn decision_focus_facts(
        &self,
        tag: &str,
    ) -> (crate::push::wire::AgentClass, Option<String>) {
        self.session_mgr.lock().unwrap().decision_focus_facts(tag)
    }

    /// The daemon's focus registry: which tag belongs to which project.
    pub(super) fn focus_registry(&self) -> Vec<crate::ipc::protocol::FocusMeta> {
        self.session_mgr.lock().unwrap().focus_registry()
    }

    /// Forget a routed connection: detach it from every session.
    pub(super) fn close_routed(&self, conn_key: &str) {
        let mut mgr = self.session_mgr.lock().unwrap();
        mgr.client_sender_registry()
            .lock()
            .unwrap()
            .remove(conn_key);
        mgr.on_client_disconnect(conn_key);
    }
}

// ── accept loops ──────────────────────────────────────────────────────────────

/// How the Unix accept loop identifies its peers.
#[derive(Clone)]
struct UnixPeers {
    verifier: Arc<dyn PeerVerifier>,
    qa_mode: bool,
}

/// Who a connection is. A Unix peer is resolved by the verifier after its
/// `Hello` (see [`PeerOrigin::resolve`]), and again for every `DecisionAnswer`
/// (see [`PeerOrigin::still_the_operator`]).
pub(super) enum PeerOrigin {
    Unix {
        verifier: Arc<dyn PeerVerifier>,
        /// A dup of the accepted socket, so the verifier can look at the peer
        /// again at answer time while the stream itself is split and owned by
        /// the read and write halves.
        fd: Arc<OwnedFd>,
        qa_mode: bool,
        /// What the verifier resolved after the `Hello`.
        info: Option<PeerInfo>,
    },
    Tcp,
    /// A WebSocket peer that presented a valid device token.
    Ws {
        device_id: String,
        /// Set when the token belongs to a satellite record: what the record
        /// says, and the channel the primary's routed reads travel on.
        satellite: Option<SatelliteLink>,
        /// Set when the connection ended because its `Hello` claimed a role
        /// its token may not have, so the socket closes 4001 rather than 1000.
        role_refused: Arc<AtomicBool>,
        /// Set once a satellite's `Hello` was accepted and it is registered
        /// with the router; until then `run_paired` drops its `publish` and
        /// `reply` frames.
        admitted: Arc<UplinkAdmission>,
        /// A watch's one-shot read (`watch_http`): the same paired session, but
        /// it answers the phone's start-up list requests and ends as soon as its
        /// replay is written, never entering the broadcast loop.
        snapshot: bool,
        /// The connection arrived over TLS (`ipc::tls`).
        secure: bool,
        /// `devices::hash_token` of the token the connection was admitted
        /// with: a rotation from a connection whose token was since replaced
        /// is refused (`token_not_current`).
        admitted_token: String,
    },
}

/// Whether a satellite's `Hello` was accepted: `is_admitted` follows the
/// registration (cleared again when the host unregisters, so frames read
/// after that are dropped), `was_admitted` never goes back. The `Hello`
/// deadline reads the second: once a `Hello` was accepted the (long expired)
/// deadline must not fire when the handler's exit clears the first, or the
/// socket would close 1008 rather than the 1000 / 4001 the handler's end
/// decides.
#[derive(Debug, Default)]
pub(super) struct UplinkAdmission {
    now: AtomicBool,
    ever: AtomicBool,
}

impl UplinkAdmission {
    pub(super) fn admit(&self) {
        self.ever.store(true, Ordering::SeqCst);
        self.now.store(true, Ordering::SeqCst);
    }

    pub(super) fn release(&self) {
        self.now.store(false, Ordering::SeqCst);
    }

    pub(super) fn is_admitted(&self) -> bool {
        self.now.load(Ordering::SeqCst)
    }

    pub(super) fn was_admitted(&self) -> bool {
        self.ever.load(Ordering::SeqCst)
    }
}

/// What `run_paired` knows about an uplink before its `Hello`.
pub(super) struct SatelliteLink {
    /// The record as read at admission (a snapshot: a level change closes the
    /// uplink with 1012).
    pub info: SatelliteInfo,
    /// The primary's routed reads for this satellite.
    /// Taken at registration: the router then holds the only sender, so
    /// replacing or ending the uplink closes the socket's request channel.
    pub req_tx: Option<mpsc::UnboundedSender<UplinkFrame>>,
}

/// A `Hello` named a role the connection's token does not allow.
pub(super) struct RoleRefused;

impl PeerOrigin {
    /// Settle the connection's trust from the peer and its `Hello` claim. The
    /// verifier runs off the async workers (it is synchronous, and a slow one
    /// must not hold up other connections), and runs the code-signing check
    /// only when the `Hello` claims to be the Mac app.
    async fn resolve(
        &mut self,
        client_kind: Option<&str>,
        role: Option<&HelloRole>,
    ) -> Result<PeerTrust, RoleRefused> {
        // A role claim on a Unix or TCP connection is ignored: those origins
        // never yield `Satellite`.
        match self {
            PeerOrigin::Unix {
                verifier,
                fd,
                qa_mode,
                info,
            } => {
                let verify_code = client_kind == Some(MAC_APP_CLIENT_KIND);
                let (verifier, peer_fd) = (Arc::clone(verifier), Arc::clone(fd));
                *info = match tokio::task::spawn_blocking(move || {
                    verifier.inspect(peer_fd.as_fd(), verify_code)
                })
                .await
                {
                    Ok(resolved) => resolved,
                    Err(e) => {
                        warn!("peer lookup failed: {e}");
                        None
                    }
                };
                Ok(classify_peer(info.as_ref(), client_kind, *qa_mode))
            }
            PeerOrigin::Tcp => Ok(PeerTrust::from_transport(Transport::Tcp)),
            PeerOrigin::Ws { satellite, .. } => match (satellite.as_ref(), role) {
                // A satellite record, a `Hello` naming that record's host and egress.
                (Some(link), Some(HelloRole::Satellite { host, egress }))
                    if *host == link.info.name && *egress == link.info.egress =>
                {
                    Ok(PeerTrust::Satellite {
                        admin: link.info.admin,
                    })
                }
                // A satellite token without the role, or with another host or
                // egress; a phone or iPad token claiming the role.
                (Some(_), _) | (None, Some(HelloRole::Satellite { .. })) => Err(RoleRefused),
                (None, _) => Ok(PeerTrust::from_transport(Transport::Ws)),
            },
        }
    }

    /// For an uplink: the record, and the channel to register with the router
    /// (once: the router keeps the only sender).
    fn take_uplink(&mut self) -> Option<(SatelliteInfo, mpsc::UnboundedSender<UplinkFrame>)> {
        match self {
            PeerOrigin::Ws {
                satellite: Some(link),
                ..
            } => link.req_tx.take().map(|tx| (link.info.clone(), tx)),
            _ => None,
        }
    }

    /// Is this a watch's snapshot-only session?
    fn is_snapshot(&self) -> bool {
        matches!(self, PeerOrigin::Ws { snapshot: true, .. })
    }

    /// Did this connection arrive over TLS? (Never for Unix or TCP.)
    fn is_secure(&self) -> bool {
        matches!(self, PeerOrigin::Ws { secure: true, .. })
    }

    /// The hash of the token a WebSocket peer was admitted with.
    fn admitted_token(&self) -> Option<&str> {
        match self {
            PeerOrigin::Ws { admitted_token, .. } => Some(admitted_token),
            _ => None,
        }
    }

    /// The device id of a WebSocket peer.
    fn ws_device(&self) -> Option<&str> {
        match self {
            PeerOrigin::Ws { device_id, .. } => Some(device_id),
            _ => None,
        }
    }

    fn info(&self) -> Option<&PeerInfo> {
        match self {
            PeerOrigin::Unix { info, .. } => info.as_ref(),
            PeerOrigin::Tcp | PeerOrigin::Ws { .. } => None,
        }
    }

    /// Re-inspect the peer now, after a `DecisionAnswer` frame was read, and
    /// check it is still the very process verified at `Hello`
    /// ([`still_same_operator`]). `Err` names what failed; any failure refuses.
    async fn still_the_operator(&self) -> Result<(), String> {
        let PeerOrigin::Unix {
            verifier,
            fd,
            info: Some(accepted),
            ..
        } = self
        else {
            return Err("DecisionAnswer refused: no verified peer to re-check".to_string());
        };
        let (verifier, peer_fd, was) = (Arc::clone(verifier), Arc::clone(fd), accepted.clone());
        let now = tokio::task::spawn_blocking(move || verifier.reinspect(peer_fd.as_fd(), &was))
            .await
            .map_err(|e| {
                format!("DecisionAnswer refused: answer-time re-inspection failed: {e}")
            })?;
        if still_same_operator(accepted, now.as_ref()) {
            return Ok(());
        }
        Err(match now {
            None => "DecisionAnswer refused: answer-time re-inspection could not identify the peer"
                .to_string(),
            Some(now) => format!(
                "DecisionAnswer refused: the peer is no longer the process verified at Hello \
                 (pid {} -> {}, pidversion {} -> {}, code {:?})",
                accepted.pid, now.pid, accepted.pidversion, now.pidversion, now.code
            ),
        })
    }
}

/// A fresh per-connection operator nonce: 64 hex digits, two v4 UUIDs' worth
/// (244 bits) from the OS CSPRNG (`uuid` draws v4 ids from `getrandom`).
fn new_operator_nonce() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

/// Constant-time equality, so a wrong nonce's timing says nothing about how
/// much of it was right.
fn nonce_matches(expected: &str, got: &str) -> bool {
    let (a, b) = (expected.as_bytes(), got.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// May this connection's `DecisionAnswer` be applied? Only for the operator
/// app, and only when the frame echoes the connection's nonce **and** the peer,
/// inspected again now, is still the process verified at `Hello`. The nonce is
/// checked first, so a frame without it never costs a re-inspection.
async fn check_operator_answer(
    origin: &PeerOrigin,
    issued: Option<&str>,
    sent: Option<&str>,
) -> Result<(), String> {
    let Some(sent) = sent else {
        return Err(
            "DecisionAnswer without operator nonce: app older than daemon? reinstall app and daemon together"
                .to_string(),
        );
    };
    if !issued.is_some_and(|issued| nonce_matches(issued, sent)) {
        return Err("DecisionAnswer refused: wrong operator nonce".to_string());
    }
    origin.still_the_operator().await
}

#[allow(clippy::too_many_arguments)]
async fn accept_loop(
    listener: UnixListener,
    peers: UnixPeers,
    tx: broadcast::Sender<ServerMsg>,
    session_mgr: Arc<Mutex<SessionManager>>,
    perri_state_dir: PathBuf,
    decisions: Arc<Mutex<DecisionRegistry>>,
    retained: RetainedCache,
    held_mother_jobs: HeldMotherJobs,
    terminals: Arc<Mutex<TerminalManager>>,
    hub: HubSlot,
    seq: Arc<SeqHub>,
) -> Result<()> {
    loop {
        match listener.accept().await {
            Ok((stream, _addr)) => {
                let terminals = Arc::clone(&terminals);
                let hub = Arc::clone(&hub);
                let rx = seq.subscribe_counted();
                let seq = Arc::clone(&seq);
                let session_mgr = Arc::clone(&session_mgr);
                let broadcast_tx = tx.clone();
                let psd = perri_state_dir.clone();
                let decisions = Arc::clone(&decisions);
                let retained = Arc::clone(&retained);
                let held = Arc::clone(&held_mother_jobs);
                let peers = peers.clone();
                tokio::spawn(async move {
                    // Keep a dup of the socket for the verifier: the stream
                    // itself moves into the handler and is split there.
                    let fd = match stream.as_fd().try_clone_to_owned() {
                        Ok(fd) => Arc::new(fd),
                        Err(e) => {
                            warn!("cannot duplicate the peer socket: {e}");
                            return;
                        }
                    };
                    let origin = PeerOrigin::Unix {
                        verifier: peers.verifier,
                        fd,
                        qa_mode: peers.qa_mode,
                        info: None,
                    };
                    if let Err(e) = handle_client(
                        stream,
                        origin,
                        rx,
                        broadcast_tx,
                        session_mgr,
                        psd,
                        decisions,
                        retained,
                        held,
                        terminals,
                        hub,
                        seq,
                    )
                    .await
                    {
                        debug!("client disconnected: {e:#}");
                    }
                });
            }
            Err(e) => {
                warn!("accept error: {e}");
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn accept_loop_tcp(
    listener: TcpListener,
    tx: broadcast::Sender<ServerMsg>,
    session_mgr: Arc<Mutex<SessionManager>>,
    perri_state_dir: PathBuf,
    decisions: Arc<Mutex<DecisionRegistry>>,
    retained: RetainedCache,
    held_mother_jobs: HeldMotherJobs,
    terminals: Arc<Mutex<TerminalManager>>,
    hub: HubSlot,
    seq: Arc<SeqHub>,
) -> Result<()> {
    loop {
        match listener.accept().await {
            Ok((stream, addr)) => {
                let terminals = Arc::clone(&terminals);
                let hub = Arc::clone(&hub);
                info!(%addr, "TCP IPC client connected");
                let rx = seq.subscribe_counted();
                let seq = Arc::clone(&seq);
                let session_mgr = Arc::clone(&session_mgr);
                let broadcast_tx = tx.clone();
                let psd = perri_state_dir.clone();
                let decisions = Arc::clone(&decisions);
                let retained = Arc::clone(&retained);
                let held = Arc::clone(&held_mother_jobs);
                tokio::spawn(async move {
                    if let Err(e) = handle_client(
                        stream,
                        PeerOrigin::Tcp,
                        rx,
                        broadcast_tx,
                        session_mgr,
                        psd,
                        decisions,
                        retained,
                        held,
                        terminals,
                        hub,
                        seq,
                    )
                    .await
                    {
                        debug!(%addr, "TCP client disconnected: {e:#}");
                    }
                });
            }
            Err(e) => {
                warn!("TCP accept error: {e}");
            }
        }
    }
}

// ── per-client task ───────────────────────────────────────────────────────────

/// The `Welcome` frame for a connection: protocol version, advertised
/// features, the operator nonce (when the peer was verified) and the built-in
/// agents this daemon runs.
fn welcome_msg(mgr: &SessionManager, operator_nonce: Option<String>) -> ServerMsg {
    let mut features = vec![
        FEATURE_WORK.to_string(),
        FEATURE_STANDUP.to_string(),
        FEATURE_MODEL.to_string(),
        FEATURE_TASKS.to_string(),
        FEATURE_APPROVALS.to_string(),
        FEATURE_LOGIN.to_string(),
        FEATURE_TERMINAL_STAGING_ONLY.to_string(),
        FEATURE_RUN_COMMAND.to_string(),
        FEATURE_COMMAND_OFFERS.to_string(),
        FEATURE_FOCUS_ACTIVITY.to_string(),
        FEATURE_DEVICE_READ_SAFE.to_string(),
        FEATURE_SLASH_COMMANDS.to_string(),
        FEATURE_CONVERSATION_HISTORY.to_string(),
        FEATURE_SESSION_QUEUE.to_string(),
        FEATURE_SESSION_MCP.to_string(),
        FEATURE_MERGED_TURNS.to_string(),
        FEATURE_TRACKER_EDIT.to_string(),
        FEATURE_TRACKER_CONFLICT_IDS.to_string(),
        FEATURE_TRACKER_ACK_DROPPED.to_string(),
        FEATURE_WS.to_string(),
        FEATURE_PAIR.to_string(),
        FEATURE_DEVICES.to_string(),
        FEATURE_SEQ.to_string(),
        crate::push::FEATURE_PRESENCE.to_string(),
    ];
    if crate::data::standup::standup_service().is_some()
        && crate::data::work::service::work_service_installed()
    {
        features.push(FEATURE_STANDUP_SEND.to_string());
    }
    if mgr.authored_prs().is_some() {
        features.push(FEATURE_AUTHORED_PRS.to_string());
        features.push(FEATURE_AUTHORED_PRS_PERRI.to_string());
        features.push(FEATURE_AUTHORED_PRS_CONFLICTS.to_string());
        if mgr.authored_pr_actions().is_some() {
            features.push(FEATURE_AUTHORED_PRS_NOTIFY.to_string());
            features.push(FEATURE_AUTHORED_PRS_ACK.to_string());
            features.push(FEATURE_AUTHORED_PRS_MERGE.to_string());
            features.push(FEATURE_AUTHORED_PRS_MERGE_QUEUE.to_string());
        }
    }
    ServerMsg::Welcome {
        protocol_version: PROTOCOL_VERSION,
        daemon_pid: std::process::id(),
        features,
        operator_nonce,
        enabled_agents: Some(mgr.enabled_agents().wire_names()),
        disabled_agents: Some(mgr.enabled_agents().disabled_names()),
        seq_epoch: None,
        host: None,
    }
}

/// Handle a single connected client over any async transport (Unix socket, TCP, …).
///
/// The caller provides a stream that implements both [`AsyncRead`] and
/// [`AsyncWrite`].  `tokio::io::split` provides transport-agnostic halves
/// whose `ReadHalf`/`WriteHalf` are always `Unpin`, so the handshake and
/// the `select!` loop below need no stream-specific code.
///
/// `origin` is the transport and, for a Unix peer, what the verifier resolved
/// about it. The connection's [`PeerTrust`] is settled from it and the `Hello`.
/// A network peer is never sent Teri/Fred data and its requests for it are
/// refused; see [`super::peer`]. Only the operator app may answer a decision.
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_client<S>(
    stream: S,
    mut origin: PeerOrigin,
    subscription: HubSubscription,
    broadcast_tx: broadcast::Sender<ServerMsg>,
    session_mgr: Arc<Mutex<SessionManager>>,
    perri_state_dir: PathBuf,
    decisions: Arc<Mutex<DecisionRegistry>>,
    retained: RetainedCache,
    held_mother_jobs: HeldMotherJobs,
    terminals: Arc<Mutex<TerminalManager>>,
    hub: HubSlot,
    seq: Arc<SeqHub>,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let (mut reader, mut writer) = tokio::io::split(stream);
    // Where every topic stood the moment the receiver was subscribed (the same
    // instant, under the hub's lock): what a lag later is measured from.
    let HubSubscription {
        rx: broadcast_rx,
        published: published_at_accept,
        seen: seen_at_accept,
    } = subscription;

    // ── Handshake ─────────────────────────────────────────────────────────────

    let hello_bytes = read_frame(&mut reader).await?;
    let hello: ClientMsg = super::codec::decode_frame(&hello_bytes)?;

    // `claimed_id` is what the client sent; used only for log context.
    // `conn_key` is a server-minted UUID used as the registry routing key so
    // that a malicious client cannot hijack another connection's targeted
    // channel by sending a pre-known client_id.
    let hello_role = match &hello {
        ClientMsg::Hello { role, .. } => role.clone(),
        _ => None,
    };
    let (claimed_id, conn_key, client_kind, merge_capable, client_build) = match hello {
        ClientMsg::Hello {
            ref client_id,
            protocol_version,
            ref client_kind,
            ref capabilities,
            role: _,
            ref client_build,
        } => {
            if protocol_version < MIN_CLIENT_VERSION {
                let err = ServerMsg::Error {
                    message: format!(
                        "protocol version {protocol_version} < required {MIN_CLIENT_VERSION}"
                    ),
                };
                let _ = write_frame(&mut writer, &serde_json::to_vec(&err)?).await;
                anyhow::bail!(
                    "client version {protocol_version} too old (need {MIN_CLIENT_VERSION}+)"
                );
            }
            (
                client_id.clone(),
                Uuid::new_v4().to_string(),
                client_kind.clone(),
                capabilities.iter().any(|c| c == FEATURE_MERGED_TURNS),
                client_build.clone(),
            )
        }
        _ => {
            let kind = frame_type(&hello_bytes);
            let err = ServerMsg::Error {
                message: format!("expected Hello, got a {kind} frame"),
            };
            let _ = write_frame(&mut writer, &serde_json::to_vec(&err)?).await;
            anyhow::bail!("unexpected first message: a {kind} frame");
        }
    };

    let trust = match origin
        .resolve(client_kind.as_deref(), hello_role.as_ref())
        .await
    {
        Ok(trust) => trust,
        Err(RoleRefused) => {
            // The socket closes 4001 (see `run_paired`).
            if let PeerOrigin::Ws { role_refused, .. } = &origin {
                role_refused.store(true, Ordering::SeqCst);
            }
            let refusal = ServerMsg::Unauthorized {
                reason: "role".to_string(),
            };
            let _ = write_frame(&mut writer, &serde_json::to_vec(&refusal)?).await;
            warn!(
                claimed_id,
                conn_key, "a connection claimed a role its token does not allow"
            );
            return Ok(());
        }
    };
    // The build the client reported (already validated by the decoder; never
    // logged): a paired device's goes in the hub, the operator app's in
    // `OPERATOR_APP` until this connection ends. Information only.
    if let PeerOrigin::Ws {
        device_id,
        satellite: None,
        ..
    } = &origin
    {
        if let Some(h) = hub.get() {
            h.note_client_build(device_id, client_build.clone());
        }
    }
    let _operator_build_guard = match (&client_build, trust == PeerTrust::OperatorApp) {
        (Some(b), true) => Some(super::client_build::OPERATOR_APP.record(&conn_key, b.clone())),
        _ => None,
    };
    // Issued only once the peer is verified as the operator app, and required
    // in every `DecisionAnswer`: bytes written before verification (say, by a
    // process that then `exec`s the app) cannot contain it.
    let operator_nonce = (trust == PeerTrust::OperatorApp).then(new_operator_nonce);
    // The only way to a terminal's input, output, size, close or restart. It
    // is held back until a `Subscribe` echoes the operator nonce and a fresh
    // look at the peer still sees the verified app (see `activate`, below):
    // frames a process buffered before `exec`ing the app cannot hold the nonce.
    let mut pending_cap = access::mint(trust);
    let mut cap: Option<OperatorCap> = None;
    // When the peer behind the cap was last inspected and found unchanged.
    let mut cap_checked_at = std::time::Instant::now();

    let mut welcome = welcome_msg(&session_mgr.lock().unwrap(), operator_nonce.clone());
    // A daemon that serves device pairing is a primary: satellites may uplink.
    if let (ServerMsg::Welcome { features, host, .. }, Some(h)) = (&mut welcome, hub.get()) {
        features.push(FEATURE_HOSTS.to_string());
        features.push(FEATURE_UPLINK.to_string());
        features.push(super::act::FEATURE_ACT.to_string());
        features.push(super::protocol::FEATURE_DEVICE_ACT_IMAGES.to_string());
        // Only a primary relays a picture: it understands `note_kind: "visual"`,
        // routes `visual_show` and re-checks every `visual_data`.
        features.push(super::protocol::FEATURE_AGENT_VISUALS.to_string());
        // Only a primary keeps phones' performance snapshots.
        features.push(super::protocol::FEATURE_CLIENT_DIAGNOSTICS.to_string());
        // A primary that answers a decision of its own sessions says so, and
        // names itself, to a network peer: the `host` the phone signs for.
        if let Some(name) = h.act_router().local_host() {
            features.push(super::protocol::FEATURE_ACT_DECIDE.to_string());
            // Only a primary that keeps the queue's states itself runs a
            // device's change to them.
            if session_mgr
                .lock()
                .unwrap()
                .perri_queue_handle()
                .is_some_and(|q| q.mode() == crate::data::perri_curation::StoreMode::Home)
            {
                features.push(super::protocol::FEATURE_ACT_PERRI_QUEUE.to_string());
            }
            if trust.is_network() {
                *host = Some(name.to_string());
                // It relays each Mac's auto-mode card and the off.
                features.push(super::protocol::FEATURE_PERRI_AUTO_STATUS.to_string());
                features.push(super::protocol::FEATURE_CHANGES_DEVICE.to_string());
            }
        }
        // TLS is served on the device listener (a hint: never a pin).
        if h.tls().is_some() {
            features.push(super::protocol::FEATURE_TLS.to_string());
        }
    }
    // The Mac's "Approvals from devices" switch is for local peers: only the
    // verified Mac app can use it, and it shows the switch only with this.
    if let ServerMsg::Welcome { features, .. } = &mut welcome {
        if !trust.is_network() {
            features.push(FEATURE_DEVICE_APPROVALS.to_string());
            features.push(super::protocol::FEATURE_DEVICE_DECISIONS.to_string());
            features.push(super::protocol::FEATURE_DEVICE_PERRI.to_string());
            features.push(super::protocol::FEATURE_DEVICE_SESSIONS.to_string());
            // Perri's review decisions, when this daemon holds them.
            if session_mgr.lock().unwrap().perri_decisions().is_some() {
                features.push(super::protocol::FEATURE_PERRI_DECISIONS.to_string());
            }
            // Perri's auto mode, when this daemon holds it.
            if session_mgr.lock().unwrap().perri_auto().is_some() {
                features.push(super::protocol::FEATURE_PERRI_AUTO.to_string());
            }
            // Perri's headless run, when this daemon holds it.
            if session_mgr.lock().unwrap().perri_run().is_some() {
                features.push(super::protocol::FEATURE_PERRI_RUN.to_string());
            }
        }
    }
    // The verified operator app is told it may manage device sharing.
    if trust == PeerTrust::OperatorApp {
        if let ServerMsg::Welcome { features, .. } = &mut welcome {
            features.push(super::protocol::FEATURE_DEVICE_SHARING.to_string());
            if session_mgr.lock().unwrap().autostart().is_some() {
                features.push(super::protocol::FEATURE_SESSION_AUTOSTART.to_string());
            }
        }
    }
    // This daemon serves the keep-awake verbs to local peers (never a network peer).
    if !trust.is_network() {
        if let (ServerMsg::Welcome { features, .. }, Some(_)) =
            (&mut welcome, session_mgr.lock().unwrap().keep_awake())
        {
            features.push(crate::ipc::protocol::FEATURE_KEEP_AWAKE.to_string());
        }
    }
    // A primary that runs the push engine (W13).
    if let (ServerMsg::Welcome { features, .. }, Some(_)) = (&mut welcome, hub.push()) {
        features.push(crate::push::FEATURE_PUSH.to_string());
        features.push(crate::push::FEATURE_PUSH_DETAIL.to_string());
    }
    // Which run of the daemon numbers the topics (the `"seq"` feature's epoch).
    if let ServerMsg::Welcome { seq_epoch, .. } = &mut welcome {
        *seq_epoch = Some(seq.epoch());
    }
    write_frame(&mut writer, &serde_json::to_vec(&welcome)?).await?;
    // Never log the nonce.
    let peer_pid = origin.info().map(|i| i.pid);
    let peer_exe = origin.info().map(|i| i.exe.display().to_string());
    if trust == PeerTrust::OperatorApp {
        info!(
            claimed_id,
            conn_key,
            ?trust,
            peer_pid,
            peer_exe,
            "operator app welcomed"
        );
    } else if let Some(note) = claim_diagnostic(origin.info(), client_kind.as_deref(), trust) {
        warn!(claimed_id, conn_key, ?trust, peer_pid, peer_exe, "{note}");
    } else {
        debug!(
            claimed_id,
            conn_key,
            ?trust,
            peer_pid,
            peer_exe,
            "client welcomed"
        );
    }

    // ── Subscribe ─────────────────────────────────────────────────────────────

    let sub_bytes = read_frame(&mut reader).await?;
    let sub: ClientMsg = super::codec::decode_frame(&sub_bytes)?;

    #[allow(clippy::type_complexity)]
    let (topics, renders_decisions, renders_approvals, capabilities, sub_nonce, resume): (
        Vec<Topic>,
        bool,
        bool,
        Vec<String>,
        Option<String>,
        ResumeRequest,
    ) = match sub {
        ClientMsg::Subscribe {
            topics,
            renders_decisions,
            renders_approvals,
            capabilities,
            operator_nonce,
            resume,
            seq_epoch,
        } => (
            topics,
            renders_decisions,
            renders_approvals,
            capabilities,
            operator_nonce,
            ResumeRequest {
                after: resume,
                epoch: seq_epoch,
            },
        ),
        ClientMsg::Ping => {
            write_frame(&mut writer, &serde_json::to_vec(&ServerMsg::Pong)?).await?;
            (vec![], false, false, vec![], None, ResumeRequest::default())
        }
        _ => {
            // The frame's type only: its content is never logged.
            anyhow::bail!("expected Subscribe, got a {} frame", frame_type(&sub_bytes));
        }
    };

    // The author's PR list is for the verified app: another local client that
    // names the topic is subscribed to everything else, but not to it.
    let mut topics = deliverable_topics(topics, trust);

    info!(
        claimed_id,
        conn_key,
        ?topics,
        renders_decisions,
        "client subscribed"
    );

    // ── Decision-modal operator accounting (W6) ───────────────────────────────
    // An empty `topics` list still means "deliver everything" for routing (see
    // `message_matches_topics`) — that is unchanged. But it no longer ALSO
    // means "I am an operator": a client that can't render a decision (e.g.
    // iOS, which subscribes with `topics: []` to get every broadcast) must not
    // be counted, or `nostromo.ask_decision`'s `no_operator` fail-fast gate is
    // defeated by a client that can never answer. A connection counts as an
    // operator iff it named `Topic::Decision` explicitly, or set
    // `renders_decisions: true` — the only way to make that claim without a
    // full topic enumeration when subscribing to everything.
    //
    // And only the verified Mac app counts (AP1): it is the only peer whose
    // answer is accepted. Any other local peer, or a network peer, still
    // receives decisions it subscribed to, but someone who can't answer must
    // not keep `ask_decision` from failing fast with `no_operator`.
    let can_answer = trust == PeerTrust::OperatorApp;
    let mut is_operator = can_answer && (topics.contains(&Topic::Decision) || renders_decisions);
    if is_operator {
        let frames = {
            let mut registry = decisions.lock().unwrap();
            registry.add_operator(&conn_key);
            registry.presence_frames()
        };
        for frame in frames {
            let _ = broadcast_tx.send(frame);
        }
    }

    // ── Approval presenters (AP0b) ────────────────────────────────────────────
    // Only the verified Mac app that says it renders approvals is a presenter: the
    // one kind of connection a permission request is held for, shown to, and
    // answered by. Tracked apart from decision operators.
    let broker = session_mgr.lock().unwrap().approvals().cloned();
    if can_answer {
        if let Some(broker) = &broker {
            broker.app_connected(&conn_key);
        }
    }
    let mut presents_approvals = false;
    let mut approvals_replay: Vec<ServerMsg> = Vec::new();
    if can_answer && renders_approvals {
        if let Some(broker) = &broker {
            presents_approvals = true;
            approvals_replay.push(ServerMsg::ApprovalsSnapshot {
                requests: broker.presenter_connected(&conn_key),
            });
            approvals_replay.extend(broker.session_rules_replay());
            approvals_replay.extend(broker.rules_replay());
        }
    }

    // ── Register per-client targeted channel ──────────────────────────────────
    // Use `conn_key` (server-minted UUID) as the registry key — not the
    // client-supplied `claimed_id` — so no remote peer can impersonate an
    // existing connection by guessing or replaying another client's id.

    // Which tags/jobs carry Teri/Fred-derived content. Held as a handle so the
    // write path never takes the session manager's lock.
    let sensitive = session_mgr.lock().unwrap().sensitive_tags();
    // A paired device (only a primary has them) is judged by what the owner's
    // devices may see, so a session opened by `[device_sharing]` can be attached.
    // TCP, routed, satellite and local peers keep the raw registry.
    let sensitive = if trust == PeerTrust::Paired {
        sensitive.for_devices()
    } else {
        sensitive
    };

    let (targeted_tx, mut targeted_rx) = mpsc::unbounded_channel::<ServerMsg>();
    {
        // The session manager keeps its own client-sender registry for session
        // attach fan-out.
        let registry = session_mgr.lock().unwrap().client_sender_registry();
        registry
            .lock()
            .unwrap()
            .insert(conn_key.clone(), targeted_tx.clone());
        session_mgr
            .lock()
            .unwrap()
            .set_client_merge_capable(&conn_key, merge_capable);
        // Only the verified Mac app hears that the conversation history changed.
        if trust == PeerTrust::OperatorApp {
            session_mgr.lock().unwrap().mark_operator_conn(&conn_key);
        }
    }

    // A paired device's live connection, so its Act state reaches it (and is
    // sent now, right after `Welcome`). Removed when this handler returns.
    // A snapshot is not a live connection: it attaches no sender.
    let _act_sender = match (trust, hub.get(), origin.ws_device()) {
        (PeerTrust::Paired, Some(h), Some(id)) if !origin.is_snapshot() => {
            Some(h.attach_sender(id, targeted_tx.clone()))
        }
        _ => None,
    };

    // The daemon's auto-start state: told to the verified operator app only,
    // now and on every change (the runner paces the changes).
    let mut autostart = None;
    if trust == PeerTrust::OperatorApp {
        let handle = session_mgr.lock().unwrap().autostart();
        if let Some(handle) = handle {
            let mut rx = handle.subscribe();
            rx.borrow_and_update();
            let _ = targeted_tx.send(handle.state_msg());
            autostart = Some((rx, handle));
        }
    }

    // Focuses a device started that the app has not seen yet: nothing replays a
    // `FocusCreated`, so the app is told now.
    if trust == PeerTrust::OperatorApp {
        for meta in session_mgr.lock().unwrap().unacknowledged_device_focuses() {
            let _ = targeted_tx.send(ServerMsg::FocusCreated { meta, host: None });
        }
    }

    // ── Satellite admission ───────────────────────────────────────────────────
    // The uplink is entered in the host table under the *record's* name (never
    // what the `Hello` claimed), and told its level and where it may pair from:
    // targeted to this connection, never broadcast.
    let mut uplink: Option<(String, u64)> = None;
    // The record's name and egress of this satellite (never what its `Hello`
    // claimed), and, for a personal one, its stream of the primary's manual
    // states.
    let mut sat_ident: Option<(String, crate::ipc::devices::Egress)> = None;
    let mut hidden_feed: Option<crate::ipc::hidden_sync::HiddenSyncFeed> = None;
    let mut sat_level = None;
    // Subscribed before `full_hosts` is read, so a change between the read and
    // the first `changed()` is not missed.
    let mut sat_epoch = match (&trust, hub.get()) {
        (PeerTrust::Satellite { .. }, Some(h)) => {
            let mut e = h.registry().subscribe_epoch();
            e.borrow_and_update();
            Some(e)
        }
        _ => None,
    };
    if let (PeerTrust::Satellite { admin }, Some(h)) = (trust, hub.get()) {
        if let Some((info, req_tx)) = origin.take_uplink() {
            // A satellite answering to the primary's own name could never be
            // told apart from the primary in a signed decision's `host`: a
            // decide meant for it would run here. Refused, closed.
            if h.act_router().local_host() == Some(info.name.as_str()) {
                if let PeerOrigin::Ws { role_refused, .. } = &origin {
                    role_refused.store(true, Ordering::SeqCst);
                }
                let refusal = ServerMsg::Unauthorized {
                    reason: "host_name_is_the_primarys".to_string(),
                };
                let _ = write_frame(&mut writer, &serde_json::to_vec(&refusal)?).await;
                warn!(
                    conn_key,
                    "a satellite's record is named like this primary: refused"
                );
                return Ok(());
            }
            let conn_id = h.router().register(&info.name, info.egress, req_tx);
            if let PeerOrigin::Ws { admitted, .. } = &origin {
                admitted.admit();
            }
            // A personal satellite is told who holds Act (a work one never is).
            h.host_connected(&info.name);
            sat_ident = Some((info.name.clone(), info.egress));
            if info.egress == crate::ipc::devices::Egress::Personal {
                hidden_feed = Some(crate::ipc::hidden_sync::HiddenSyncFeed::new());
            }
            uplink = Some((info.name, conn_id));
            let pair_from = h.registry().full_hosts();
            let _ = targeted_tx.send(ServerMsg::DeviceAdminLevel {
                level: admin,
                pair_from: pair_from.clone(),
            });
            sat_level = Some((admin, pair_from));
        }
    }
    if sat_level.is_none() {
        sat_epoch = None;
    }
    // A local client of a primary that follows the device list is on the
    // operator's own machine: it may do everything.
    if !trust.is_network() && hub.get().is_some() && topics.contains(&Topic::Devices) {
        let _ = targeted_tx.send(ServerMsg::DeviceAdminLevel {
            level: crate::ipc::devices::SatelliteAdmin::Full,
            pair_from: vec![],
        });
    }

    // A local client of a satellite that follows the device list is told the
    // level the primary granted (narrowed locally) and the latest list.
    if !trust.is_network() && hub.get().is_none() && topics.contains(&Topic::Devices) {
        if let Some(relay) = hub.relay() {
            relay.subscribe_devices(&conn_key, &targeted_tx);
        }
    }

    // ── Terminal stream ───────────────────────────────────────────────────────
    // A terminal's replay and output reach this connection only through this
    // bounded stream, and only an operator-app connection is registered for
    // one. (Keeping the sender here keeps the receiver open for everyone.)
    let (terminal_stream_tx, mut terminal_stream_rx) =
        mpsc::channel::<terminal::StreamBatch>(terminal::STREAM_CAPACITY);
    // Activate the cap (and register the connection with the terminal
    // manager) once a `Subscribe` echoes the nonce and the peer re-checks.
    let activate = |pending: &mut Option<OperatorCap>,
                    cap: &mut Option<OperatorCap>,
                    capabilities: Vec<String>| {
        if let Some(granted) = pending.take() {
            lock_terminals(&terminals).register_conn(
                &granted,
                &conn_key,
                terminal::OperatorConn {
                    stream: terminal_stream_tx.clone(),
                    capabilities,
                    targeted: targeted_tx.clone(),
                    staging_enabled: true,
                    offers_enabled: true,
                },
            );
            *cap = Some(granted);
        }
    };
    if pending_cap.is_some() {
        match check_operator_answer(&origin, operator_nonce.as_deref(), sub_nonce.as_deref()).await
        {
            Ok(()) => {
                activate(&mut pending_cap, &mut cap, capabilities);
                cap_checked_at = std::time::Instant::now();
            }
            Err(e) => debug!(conn_key, "terminal verbs not enabled yet: {e}"),
        }
    }

    // The requests already held, for a connection that just became a presenter
    // (registered above, so one held from here on is also broadcast to it; the
    // app dedupes by request id).
    replay_messages(&mut writer, std::mem::take(&mut approvals_replay)).await;

    // ── Resume — what the topics this client names published since ───────────
    // First of the replays, so the fresh snapshots that follow are the last word
    // on a topic: a replayed frame is older than they are. Each frame passes the
    // same gate as the live path, so a peer is replayed nothing it would not have
    // been sent live (the rings hold frames before any peer's trust filter).
    let ResumePlan {
        frames: resume_frames,
        covered: resume_covered,
        high_water: resume_high_water,
        gaps: resume_gaps,
    } = plan_resume(&seq, &resume, &topics, ReplayView::of(trust));
    for stamped in resume_frames {
        if let Some(bytes) = broadcast_bytes(
            stamped,
            &topics,
            presents_approvals,
            trust,
            &sensitive,
            Viewer::of(&origin, &hub),
        ) {
            if write_outbound(&mut writer, &bytes, &conn_key)
                .await
                .is_err()
            {
                return Ok(());
            }
        }
    }

    // ── Claude sign-in replay — who is waiting for one, as of now ─────────────
    // The whole picture (REPLACE semantics), so a client that connects while a
    // session waits shows it at once. `LocalOnly`: a network peer is sent none.
    if !trust.is_network() {
        let snapshot = session_mgr.lock().unwrap().login_snapshot();
        replay_messages(&mut writer, [snapshot]).await;
    }

    // ── Layout replay — push existing pane trees to newly subscribed client ──
    // A freshly connected or reconnected client would otherwise see empty panes
    // until the agent next sends a structural mutation. Replay one FocusLayout
    // per registered focus so the client starts with a complete picture.
    // `focused_pane` is omitted (None) — the registry does not persist it;
    // the client re-establishes it.
    if subscribed(&topics, Topic::Layout) {
        let mut snapshots: Vec<ServerMsg> = {
            let mgr = session_mgr.lock().unwrap();
            if let Some(reg) = mgr.pane_registry() {
                reg.lock()
                    .unwrap()
                    .all_layouts()
                    .into_iter()
                    .map(|(tag, tree, focused)| ServerMsg::FocusLayout {
                        tag,
                        tree,
                        focused_pane: focused,
                    })
                    .collect()
            } else {
                vec![]
            }
        };
        // Live pane content for every bound pane, so a (re)connecting client
        // is never left staring at an assembled-but-empty workspace (D8).
        // Appended after the FocusLayout replay so structure always precedes
        // content on the wire, matching every other broadcast in this protocol.
        {
            // Clone the provider handle and drop the lock before calling into
            // it — `bound_pane_contents()` can reach a `get_file`-bound pane's
            // `file_root()`, which locks this exact `Arc<Mutex<SessionManager>>`
            // again to resolve the focus's cwd. `std::sync::Mutex` is not
            // reentrant, so holding the guard across that call self-deadlocks
            // the connection handler the moment any pane is bound to
            // `nostromo.get_file` — on every reconnect and every daemon-restart
            // replay, not as a rare corner case.
            let provider = session_mgr.lock().unwrap().pane_content_provider();
            if let Some(provider) = provider {
                snapshots.extend(provider.bound_pane_contents());
            }
        }
        // A network peer is replayed only what it could also be sent live: the
        // layout and pane content of a sensitive focus never leave this box.
        // (Pane content of an ordinary dynamic focus is still replayed — the
        // exposure of the rest of the daemon is tracked separately, see
        // `peer.rs`.)
        replay_messages(
            &mut writer,
            snapshots
                .into_iter()
                .filter_map(|m| outbound(trust, m, &sensitive)),
        )
        .await;
    }

    // ── Terminal list — every terminal's metadata, local clients only ─────────
    // After the layout replay, so the panes the terminals live in are known.
    if !trust.is_network() {
        let list = lock_terminals(&terminals).terminal_list_msg();
        replay_messages(&mut writer, [list]).await;
    }

    // ── Tracker replay — each bound focus's board and summary ─────────────────
    // Not behind a topic (like the task frames): a client that never heard of
    // trackers ignores the type. A network peer is replayed only the summary
    // of a non-sensitive focus; the board frame is `LocalOnly`.
    {
        // Clone the handle and drop the manager lock before calling into it.
        let provider = session_mgr.lock().unwrap().tracker_frame_provider();
        if let Some(provider) = provider {
            replay_messages(
                &mut writer,
                provider
                    .tracker_frames()
                    .into_iter()
                    .filter_map(|m| outbound(trust, m, &sensitive)),
            )
            .await;
        }
    }

    // ── Activity replay — snapshot + health on (re)connect ────────────────────
    // A reconnecting client must never be left presenting a stale last-known
    // event as if it were current, and it must be able to tell a genuinely
    // quiet focus apart from a broken ingestion path — so both a snapshot per
    // known focus and one health verdict are pushed immediately on attach,
    // mirroring the Layout replay above (D4).
    if topics.contains(&Topic::Activity) {
        let (snapshots, mut health_msg): (Vec<ServerMsg>, ServerMsg) = {
            let mgr = session_mgr.lock().unwrap();
            let snapshots = mgr
                .known_focus_tags()
                .into_iter()
                .map(|tag| {
                    let streams = activity_streams_wire(&mgr, &tag);
                    ServerMsg::ActivitySnapshot { tag, streams }
                })
                .collect();

            let hook_installed = crate::activity::hook_status::hook_installed(
                &crate::activity::hook_status::default_settings_path(),
            );
            let health_msg = activity_health_msg(&mgr, hook_installed);
            (snapshots, health_msg)
        };
        // What the replay rings hold, for the operator's health read-out.
        if let ServerMsg::ActivityHealth { replay, .. } = &mut health_msg {
            *replay = Some(seq.usage());
        }
        replay_messages(
            &mut writer,
            snapshots
                .into_iter()
                .chain(std::iter::once(health_msg))
                .filter_map(|m| outbound(trust, m, &sensitive)),
        )
        .await;
    }

    // ── Perri replay — push the current queue/current-PR to a new client ──
    // `PerriState` is only broadcast on watch change, and the daemon's one
    // initial broadcast happens at daemon start, not per attach. Without this
    // a client attaching to a running daemon shows an empty PR list for up to
    // `pr_queue_poll_secs` (60s) — visible on iOS, whose Perri tab and tab
    // badge read `DaemonStore.perriQueue`.
    //
    // Per focus (W7 — D7), exactly like the broadcaster: one frame for each
    // focus the daemon would address, each carrying only that focus's PR.
    // The provider lives inside `SessionManager`, so take what it needs under
    // the lock and call it after the lock is released.
    if subscribed(&topics, Topic::Perri) {
        let (provider, focus_tags) = {
            let mgr = session_mgr.lock().unwrap();
            let tags: Vec<String> = mgr.focus_registry().into_iter().map(|f| f.tag).collect();
            (mgr.perri_state_provider(), tags)
        };
        let frames = provider
            .map(|p| p.perri_states(&focus_tags))
            .unwrap_or_default();
        replay_messages(
            &mut writer,
            frames
                .into_iter()
                .filter_map(|m| outbound(trust, m, &sensitive)),
        )
        .await;
    }

    // ── Retained replay — latest Teri/Fred/work frames, local clients only ────
    // A network peer is never replayed anything retained (all of it is
    // sensitive); it gets one `Withheld` notice instead.
    // A `Paired` device is replayed every retained frame its trust allows and
    // told once which topics are not shared.
    match trust {
        PeerTrust::Tcp | PeerTrust::Routed => replay_messages(&mut writer, [withheld_msg()]).await,
        // A satellite subscribes to the device list only; nothing is retained for it.
        PeerTrust::Satellite { .. } => {}
        PeerTrust::Paired => {
            let frames = retained_matching(&retained, &topics, None)
                .into_iter()
                .filter(|m| !covered_by_resume(&resume_covered, m))
                .filter_map(|m| outbound(trust, m, &sensitive))
                .filter_map(|m| for_device_kind(m, trust, Viewer::of(&origin, &hub)))
                .chain(std::iter::once(withheld_msg_for(trust)));
            replay_messages(&mut writer, frames).await;
        }
        PeerTrust::OperatorApp | PeerTrust::LocalOther => {
            // Slack's retained state is the Mac app's alone (`may_receive`).
            let frames = retained_matching(&retained, &topics, None)
                .into_iter()
                .filter(|m| !covered_by_resume(&resume_covered, m))
                .filter(|m| may_receive(trust, m, &sensitive))
                .map(|m| local_replay(trust, m));
            replay_messages(&mut writer, frames).await
        }
    }
    // A topic the ring could not catch up has just been replayed its snapshot:
    // say that updates in between are lost.
    replay_messages(
        &mut writer,
        resume_gaps
            .into_iter()
            .filter_map(|m| outbound(trust, m, &sensitive)),
    )
    .await;

    // ── Model replay — catalogue, defaults and every focus's model state ──────
    // Every peer: a network peer is withheld the state of a sensitive focus by
    // the same filter as that focus's transcript.
    if wants_model(&topics) {
        let frames = model_replay(&session_mgr);
        replay_messages(
            &mut writer,
            frames
                .into_iter()
                .filter_map(|m| outbound(trust, m, &sensitive)),
        )
        .await;
    }

    // ── Snapshot end (a watch's one-shot read) ────────────────────────────────
    // The replay above is complete. Answer what the phone asks for at start (the
    // focus and session lists) straight away, written through the same gates as
    // a targeted reply, then end: the stream closing is the "complete" signal.
    let snapshot_only = origin.is_snapshot();
    if snapshot_only {
        // The primary's own jobs and held approvals are broadcast with no host
        // and so are not retained: a phone hears them live. A snapshot reads
        // their current state and writes each through the exact path a live
        // frame takes (topic, trust gate, sharing rule, redaction).
        let (own_jobs, held) = {
            let mgr = session_mgr.lock().unwrap();
            (
                mgr.own_jobs(),
                mgr.approvals().map(|b| b.held_counts()).unwrap_or_default(),
            )
        };
        let own = own_jobs
            .map(|jobs| ServerMsg::MotherJobs { jobs, host: None })
            .into_iter()
            .chain(
                held.into_iter()
                    .map(|(tag, count)| ServerMsg::ApprovalPending {
                        tag,
                        count,
                        host: None,
                        devices_may_answer: false,
                        agent_class: None,
                        repo: None,
                        repo_owner: None,
                    }),
            );
        for msg in own {
            if let Some(bytes) = broadcast_bytes(
                Stamped::unsequenced(msg),
                &topics,
                presents_approvals,
                trust,
                &sensitive,
                Viewer::of(&origin, &hub),
            ) {
                if write_outbound(&mut writer, &bytes, &conn_key)
                    .await
                    .is_err()
                {
                    break;
                }
            }
        }
        // Where the watch's own Act grant stands, and the open offer if a raise
        // waits for its confirm: what a live connection is told after
        // `Welcome` (`attach_sender`), so a watch can confirm over HTTP.
        if let (Some(h), Some(id)) = (hub.get(), origin.ws_device()) {
            let _ = targeted_tx.send(h.act_state_for(id));
            if let Some(offer) = h.act_offer_for(id) {
                let _ = targeted_tx.send(offer);
            }
        }
        for request in [
            ClientMsg::FocusList { host: None },
            ClientMsg::SessionList { host: None },
        ] {
            handle_client_msg(
                request,
                trust,
                origin.info(),
                None,
                &sensitive,
                &conn_key,
                &claimed_id,
                &session_mgr,
                &targeted_tx,
                &broadcast_tx,
                &perri_state_dir,
                &decisions,
                &held_mother_jobs,
                None,
                &terminals,
            );
        }
        while let Ok(msg) = targeted_rx.try_recv() {
            let Some(msg) = outbound(trust, msg, &sensitive) else {
                continue;
            };
            let Some(msg) = without_notes_unless_model(msg, &topics, trust) else {
                continue;
            };
            let msg = for_satellite(msg, trust, origin.ws_device());
            let msg = without_operator_presence(msg, trust);
            let Some(msg) = for_device_kind(msg, trust, Viewer::of(&origin, &hub)) else {
                continue;
            };
            let Ok(bytes) = serde_json::to_vec(&msg) else {
                continue;
            };
            if write_outbound(&mut writer, &bytes, &conn_key)
                .await
                .is_err()
            {
                break;
            }
        }
    }

    // ── Broadcast queue ───────────────────────────────────────────────────────
    // A task of its own takes the connection's frames off the broadcast channel
    // into a bounded queue, so a client that reads slowly costs only itself:
    // when the queue is full its frames are dropped (and remembered, to be
    // reported as a `Gap`) instead of lagging the receiver unnoticed.
    let filter = Arc::new(Mutex::new(BroadcastFilter {
        topics: topics.clone(),
        presents_approvals,
    }));
    let dropping = Arc::new(AtomicBool::new(false));
    let drained = Arc::new(Notify::new());
    let close_local = (!trust.is_network()).then(|| Arc::new(Notify::new()));
    let (processed_tx, mut processed_rx) = watch::channel(0u64);
    let (queue_tx, mut queue_rx) = mpsc::channel::<Queued>(CLIENT_QUEUE_CAP);
    let forwarder = tokio::spawn(forward_broadcasts(
        broadcast_rx,
        queue_tx,
        ForwardCtl {
            filter: Arc::clone(&filter),
            dropping: Arc::clone(&dropping),
            drained: Arc::clone(&drained),
            processed: processed_tx,
            close_local: close_local.clone(),
        },
        resume_high_water,
        seen_at_accept,
        Arc::clone(&seq),
    ));

    // ── Main loop (broadcast + targeted + client reads) ───────────────────────

    // `read_frame` is not cancel-safe (a frame is a header read then a body
    // read), and the `select!` below drops whichever branch loses. Reading in
    // a task of its own and receiving whole frames here means a broadcast
    // arriving mid-frame cannot drop half a frame and desync the stream.
    let (frame_tx, mut frames) = mpsc::channel::<Result<Vec<u8>>>(16);
    let reader_task = tokio::spawn(async move {
        loop {
            let frame = read_frame(&mut reader).await;
            let failed = frame.is_err();
            if frame_tx.send(frame).await.is_err() || failed {
                break;
            }
        }
    });

    // A paired device's reads of this daemon's own sessions end when they are held.
    let attach_watch = (trust == PeerTrust::Paired).then(|| {
        spawn_device_attach_watch(
            Arc::clone(&session_mgr),
            sensitive.clone(),
            conn_key.clone(),
            targeted_tx.clone(),
        )
    });

    let result: Result<()> = loop {
        if snapshot_only {
            break Ok(());
        }
        tokio::select! {
            // Broadcast events (activity, Mother, etc.), from the bounded queue.
            queued = queue_rx.recv() => {
                let Some(queued) = queued else {
                    // The broadcast channel closed: the daemon is going down.
                    break Ok(());
                };
                if write_queued(
                    &mut writer,
                    queued,
                    (&topics, presents_approvals),
                    (trust, &sensitive, Viewer::of(&origin, &hub)),
                    &conn_key,
                )
                .await
                .is_err()
                {
                    break Ok(());
                }
                // A queue that is dropping frames is told when it has drained.
                if dropping.load(Ordering::Relaxed) && queue_rx.len() < CLIENT_QUEUE_RESUME_BELOW {
                    drained.notify_one();
                }
            }

            // A frame with no topic could not be queued for this (local) client:
            // reconnecting is the only way to be sure nothing it needs is missing.
            _ = async {
                match &close_local {
                    Some(close) => close.notified().await,
                    None => std::future::pending().await,
                }
            } => {
                warn!(conn_key, "closing a local connection that fell behind on frames with no topic");
                break Ok(());
            }

            // Terminal replay/output for the terminals this connection is
            // attached to (operator app only; see the terminal stream above).
            // Only while the cap stands: once a re-check failed, what was
            // already queued is never written to that peer.
            Some(batch) = terminal_stream_rx.recv(), if cap.is_some() => {
                let mut failed = false;
                for msg in batch {
                    let Some(msg) = outbound(trust, msg, &sensitive) else {
                        continue;
                    };
                    let bytes = match serde_json::to_vec(&msg) {
                        Ok(b) => b,
                        Err(e) => { warn!("serialise terminal frame: {e}"); continue; }
                    };
                    if write_outbound(&mut writer, &bytes, &conn_key).await.is_err() {
                        failed = true;
                        break;
                    }
                }
                if failed {
                    break Ok(());
                }
            }

            // Targeted messages (session replies, refusals, errors).
            Some(msg) = targeted_rx.recv() => {
                // A run frame queued for this connection is never written once
                // its cap is gone (a failed re-check revokes it): the output,
                // the command and the records are the operator app's alone. A
                // refusal is the one run frame any local peer is answered with.
                if cap.is_none() && is_operator_only_run_frame(&msg) {
                    continue;
                }
                // A broadcast frame published before this reply was produced (a
                // spawn broadcasts `FocusCreated`, then answers) is written first,
                // as it was when frames went straight from the channel to this
                // loop. It passes two tasks on the way (the sequencer, then this
                // connection's forwarder), so wait, a bounded time, until both
                // have got through everything published so far, then write what
                // the queue holds now (and no more: frames that keep arriving
                // do not hold the reply up).
                let target = seq.sync_point().await;
                let timed_out = tokio::time::timeout(
                    seq::ORDER_WAIT,
                    processed_rx.wait_for(|got| published_at_accept + *got >= target),
                )
                .await
                .is_err();
                if timed_out {
                    seq.note_ordering_timeout();
                }
                let mut failed = false;
                for _ in 0..queue_rx.len() {
                    let Ok(queued) = queue_rx.try_recv() else { break };
                    if write_queued(
                        &mut writer,
                        queued,
                        (&topics, presents_approvals),
                        (trust, &sensitive, Viewer::of(&origin, &hub)),
                        &conn_key,
                    )
                    .await
                    .is_err()
                    {
                        failed = true;
                        break;
                    }
                }
                if failed {
                    break Ok(());
                }
                if dropping.load(Ordering::Relaxed) && queue_rx.len() < CLIENT_QUEUE_RESUME_BELOW {
                    drained.notify_one();
                }
                // Targeted frames (session transcripts, replies, summaries)
                // go through the same gate as broadcasts; the only
                // sensitive frames a network peer gets are refusals.
                // An approval card is withheld from every trust by `may_receive`;
                // this targeted queue is the one place it is written, and only to
                // a paired device (the router put it here after its own Act
                // checks: a card reaches no other connection's queue).
                // The down path's own check: a manual state is written to a
                // personal satellite's uplink and to no other connection.
                let down_egress = sat_ident.as_ref().map(|(_, e)| *e);
                if !crate::ipc::hidden_sync::down_allowed(down_egress, &msg) {
                    warn!(code = "not_on_this_mac", "perri hidden sync withheld");
                    continue;
                }
                let Some(msg) = targeted_outbound(trust, msg, &sensitive) else {
                    continue;
                };
                let Some(msg) = without_notes_unless_model(msg, &topics, trust) else {
                    continue;
                };
                let msg = for_satellite(msg, trust, origin.ws_device());
                let msg = without_operator_presence(msg, trust);
                let Some(msg) = for_device_kind(msg, trust, Viewer::of(&origin, &hub)) else {
                    continue;
                };
                let bytes = match serde_json::to_vec(&msg) {
                    Ok(b) => b,
                    Err(e) => { warn!("serialise targeted msg: {e}"); continue; }
                };
                if write_outbound(&mut writer, &bytes, &conn_key).await.is_err() {
                    break Ok(());
                }
            }

            // A personal satellite is sent the primary's manual states: on
            // admission, then after a change, at most twice a second.
            sync = async {
                match hidden_feed.as_mut() {
                    Some(feed) => {
                        feed.next(|| {
                            session_mgr
                                .lock()
                                .unwrap()
                                .perri_queue_handle()
                                .and_then(|h| h.subscribe_sync())
                        })
                        .await
                    }
                    None => std::future::pending().await,
                }
            } => {
                let _ = targeted_tx.send(sync);
            }

            // The auto-start state changed (operator app only).
            changed = async {
                match autostart.as_mut() {
                    Some((rx, _)) => rx.changed().await,
                    None => std::future::pending().await,
                }
            } => {
                match (changed, &autostart) {
                    (Ok(()), Some((_, handle))) => {
                        let _ = targeted_tx.send(handle.state_msg());
                    }
                    _ => autostart = None,
                }
            }

            // A satellite's registry changed: a change in who the `full` hosts
            // are is sent to it (its own level changing closes the uplink
            // instead, see `run_paired`).
            changed = async {
                match sat_epoch.as_mut() {
                    Some(e) => e.changed().await,
                    None => std::future::pending().await,
                }
            } => {
                if changed.is_err() {
                    sat_epoch = None;
                    continue;
                }
                if let (Some((level, last)), Some(h), Some(id)) =
                    (sat_level.as_mut(), hub.get(), origin.ws_device())
                {
                    let still_level = h
                        .registry()
                        .satellite_info(id)
                        .is_some_and(|rec| rec.admin == *level);
                    let now = h.registry().full_hosts();
                    if still_level && now != *last {
                        *last = now.clone();
                        let _ = targeted_tx.send(ServerMsg::DeviceAdminLevel {
                            level: *level,
                            pair_from: now,
                        });
                    }
                }
            }

            // Commands from client
            frame = frames.recv() => {
                match frame.unwrap_or_else(|| Err(anyhow::anyhow!("reader task ended"))) {
                    Ok(bytes) => {
                        let msg: ClientMsg = match super::codec::decode_frame(&bytes) {
                            Ok(m) => m,
                            Err(e) => {
                                // `e` carries no frame content (see `FrameDecodeError`).
                                warn!(claimed_id, conn_key, "bad ClientMsg: {e}");
                                continue;
                            }
                        };
                        // A satellite publishes; it does not consume. Everything but
                        // its handshake, topics, `Ping` and the device-admin verbs is
                        // refused here, before any other gate and never routed.
                        if matches!(trust, PeerTrust::Satellite { .. }) && !satellite_allowed(&msg) {
                            audit_fred_archive_refusal(&msg, trust);
                            refuse_over_network(&msg, &targeted_tx);
                            continue;
                        }
                        // A personal satellite's manual-state write or read:
                        // answered by the queue handle this primary keeps.
                        if matches!(trust, PeerTrust::Satellite { .. })
                            && matches!(
                                msg,
                                ClientMsg::PerriHiddenWrite { .. }
                                    | ClientMsg::PerriHiddenHistory { .. }
                            )
                        {
                            serve_hidden_from_satellite(
                                msg,
                                sat_ident.as_ref(),
                                &session_mgr,
                                &targeted_tx,
                            );
                            continue;
                        }
                        // A later `Subscribe` replaces the topic list: a client
                        // that learned from `Welcome.features` that the daemon
                        // serves `work` adds it this way.
                        if let ClientMsg::Subscribe { topics: new_topics, renders_decisions, renders_approvals, capabilities, operator_nonce: sent, .. } = msg {
                            let new_topics = deliverable_topics(new_topics, trust);
                            if let Some(cap) = &cap {
                                lock_terminals(&terminals).set_capabilities(cap, &conn_key, capabilities);
                            } else if pending_cap.is_some() {
                                match check_operator_answer(&origin, operator_nonce.as_deref(), sent.as_deref()).await {
                                    Ok(()) => {
                                        activate(&mut pending_cap, &mut cap, capabilities);
                                        cap_checked_at = std::time::Instant::now();
                                    }
                                    Err(e) => debug!(conn_key, "terminal verbs not enabled yet: {e}"),
                                }
                            }
                            if can_answer && !is_operator && (new_topics.contains(&Topic::Decision) || renders_decisions) {
                                decisions.lock().unwrap().add_operator(&conn_key);
                                is_operator = true;
                            }
                            // A resubscribe that claims it renders approvals makes the
                            // verified app a presenter (and replays what is held); it
                            // stays one until the connection ends.
                            if can_answer && renders_approvals && !presents_approvals {
                                if let Some(broker) = &broker {
                                    presents_approvals = true;
                                    let requests = broker.presenter_connected(&conn_key);
                                    let mut frames = vec![ServerMsg::ApprovalsSnapshot { requests }];
                                    frames.extend(broker.session_rules_replay());
                                    frames.extend(broker.rules_replay());
                                    replay_messages(&mut writer, frames).await;
                                }
                            } else if presents_approvals && !renders_approvals {
                                // Resubscribing without it gives the status up.
                                presents_approvals = false;
                                if let Some(broker) = &broker {
                                    broker.presenter_revoked(&conn_key);
                                }
                            }
                            // Replay retained frames only for the topics this
                            // subscribe adds; a network peer gets none.
                            let mut frames = match trust {
                                PeerTrust::Tcp | PeerTrust::Routed | PeerTrust::Satellite { .. } => vec![],
                                PeerTrust::Paired => retained_matching(&retained, &new_topics, Some(&topics))
                                    .into_iter()
                                    .filter_map(|m| outbound(trust, m, &sensitive))
                                    .filter_map(|m| for_device_kind(m, trust, Viewer::of(&origin, &hub)))
                                    .collect(),
                                PeerTrust::OperatorApp | PeerTrust::LocalOther => {
                                    retained_matching(&retained, &new_topics, Some(&topics))
                                        .into_iter()
                                        .filter(|m| may_receive(trust, m, &sensitive))
                                        .map(|m| local_replay(trust, m))
                                        .collect()
                                }
                            };
                            if wants_model(&new_topics) && !wants_model(&topics) {
                                frames.extend(
                                    model_replay(&session_mgr)
                                        .into_iter()
                                        .filter_map(|m| outbound(trust, m, &sensitive)),
                                );
                            }
                            // A local client that now follows the device list is told it may do everything.
                            if !trust.is_network()
                                && hub.get().is_some()
                                && new_topics.contains(&Topic::Devices)
                                && !topics.contains(&Topic::Devices)
                            {
                                frames.push(ServerMsg::DeviceAdminLevel {
                                    level: crate::ipc::devices::SatelliteAdmin::Full,
                                    pair_from: vec![],
                                });
                            }
                            if !trust.is_network()
                                && hub.get().is_none()
                                && new_topics.contains(&Topic::Devices)
                                && !topics.contains(&Topic::Devices)
                            {
                                if let Some(relay) = hub.relay() {
                                    relay.subscribe_devices(&conn_key, &targeted_tx);
                                }
                            }
                            topics = new_topics;
                            *filter.lock().unwrap() = BroadcastFilter {
                                topics: topics.clone(),
                                presents_approvals,
                            };
                            replay_messages(&mut writer, frames).await;
                            continue;
                        }
                        // A read-only kind (an Apple TV, an unknown kind) is
                        // refused every verb but reading, before any dispatch.
                        if trust == PeerTrust::Paired {
                            let read_only_kind = origin
                                .ws_device()
                                .zip(hub.get())
                                .and_then(|(id, h)| h.registry().kind_of(id));
                            if read_only_kind.is_some_and(|k| !crate::ipc::peer::kind_allows(k, &msg)) {
                                audit_fred_archive_refusal(&msg, trust);
                                let _ = targeted_tx.send(network_refusal_reply(&msg));
                                continue;
                            }
                        }
                        // A `DecisionAnswer` from the operator app is checked
                        // here, where awaiting is possible: the nonce, then a
                        // fresh look at the peer. The dispatch below applies it
                        // only on `Some(Ok(()))`.
                        let answer_check = match &msg {
                            ClientMsg::DecisionAnswer { operator_nonce: sent, .. }
                            | ClientMsg::ApprovalAnswer { operator_nonce: sent, .. }
                            | ClientMsg::ApprovalRevokeSessionRule { operator_nonce: sent, .. }
                            | ClientMsg::ApprovalRemoveRule { operator_nonce: sent, .. }
                            | ClientMsg::ApprovalRulesKeep { operator_nonce: sent, .. }
                            | ClientMsg::ApprovalRulesDiscard { operator_nonce: sent, .. }
                            | ClientMsg::ApprovalsLogQuery { operator_nonce: sent, .. }
                            | ClientMsg::ApprovalsLogEntry { operator_nonce: sent, .. }
                            | ClientMsg::ClaudeLoginAction { operator_nonce: sent, .. }
                            | ClientMsg::SessionQueueTakeBack { operator_nonce: sent, .. }
                            | ClientMsg::SessionQueueRemove { operator_nonce: sent, .. }
                            | ClientMsg::PaneAction { operator_nonce: sent, .. }
                            | ClientMsg::TrackerEdit { operator_nonce: sent, .. }
                            | ClientMsg::DeviceActAccept { operator_nonce: sent, .. }
                            | ClientMsg::DeviceActAcceptancesGet { operator_nonce: sent, .. }
                            | ClientMsg::FocusDeviceSendSet { operator_nonce: sent, .. }
                            | ClientMsg::DeviceApprovalsSet { operator_nonce: sent, .. }
                            | ClientMsg::DeviceDecisionsSet { operator_nonce: sent, .. }
                            | ClientMsg::DevicePerriSet { operator_nonce: sent, .. }
                            | ClientMsg::DeviceSessionsSet { operator_nonce: sent, .. }
                            | ClientMsg::PerriDecisionAnswer { operator_nonce: sent, .. }
                            | ClientMsg::PerriRunStart { operator_nonce: sent, .. }
                            // Turning it off needs no nonce and waits for no check.
                            | ClientMsg::PerriAutoSet { enabled: true, operator_nonce: sent, .. }
                            | ClientMsg::DeviceSharingGet { operator_nonce: sent }
                            | ClientMsg::DeviceSharingSet { operator_nonce: sent, .. }
                            | ClientMsg::SessionSharingSet { operator_nonce: sent, .. }
                            | ClientMsg::DeviceActivityQuery { operator_nonce: sent, .. }
                            | ClientMsg::SlackConversationRequest { operator_nonce: sent, .. }
                            | ClientMsg::SlackMarkRead { operator_nonce: sent, .. }
                            | ClientMsg::FredArchive { operator_nonce: sent, .. }
                            | ClientMsg::FredUndoArchive { operator_nonce: sent, .. }
                            | ClientMsg::FredArchiveConsent { operator_nonce: sent, .. }
                            | ClientMsg::SlackSignIn { operator_nonce: sent, .. }
                            | ClientMsg::SlackSignOut { operator_nonce: sent, .. }
                                if trust == PeerTrust::OperatorApp =>
                            {
                                Some(check_operator_answer(&origin, operator_nonce.as_deref(), sent.as_deref()).await)
                            }
                            _ => None,
                        };
                        // Opening, attaching, closing and restarting a terminal
                        // re-check the peer every time; input and resize at most
                        // every `TERMINAL_RECHECK` (the check verifies code
                        // signing: too slow for every keystroke). A failed check
                        // revokes the cap for good: a process that took over the
                        // app's socket gets nothing more.
                        let recheck = cap.is_some()
                            && match &msg {
                                ClientMsg::TerminalOpenLocal { .. }
                                | ClientMsg::TerminalAttach { .. }
                                // Running a command on this Mac.
                                | ClientMsg::RunCommandStart { .. }
                                | ClientMsg::RunCommandStop { .. }
                                | ClientMsg::CommandOffersSetEnabled { .. }
                                | ClientMsg::TerminalClose { .. }
                                | ClientMsg::TerminalRestart { .. }
                                // Connect is the act that opens a production shell.
                                | ClientMsg::RemoteShellOpen { .. }
                                | ClientMsg::RemoteShellAnswer { .. }
                                // An invite, or a selection, sends a terminal's output to a model.
                                | ClientMsg::TerminalFollowInvite { .. }
                                | ClientMsg::TerminalFollowInviteStagingOnly { .. }
                                | ClientMsg::TerminalSendSelection { .. } => true,
                                ClientMsg::TerminalInput { .. } | ClientMsg::TerminalResize { .. } => {
                                    cap_checked_at.elapsed() >= TERMINAL_RECHECK
                                }
                                _ => false,
                            };
                        if recheck {
                            match origin.still_the_operator().await {
                                Ok(()) => cap_checked_at = std::time::Instant::now(),
                                Err(e) => {
                                    warn!(conn_key, "terminal access revoked: {e}");
                                    if let Some(revoked) = cap.take() {
                                        unregister_operator(&terminals, &revoked, &conn_key);
                                        // Drop what was queued for the peer that failed.
                                        while terminal_stream_rx.try_recv().is_ok() {}
                                    }
                                }
                            }
                        }
                        // `nostromo push status` / `push test`: a local peer's.
                        if crate::push::admin::handle(&hub, &msg, trust, &targeted_tx) {
                            continue;
                        }
                        // A paired phone's push verbs (W13), scoped to its own device
                        // record. Every other peer falls through to the refusal.
                        if let Some(push) = hub.push() {
                            if push.dispatch(&msg, trust, origin.ws_device(), &targeted_tx)
                                == crate::push::Dispatched::Handled
                            {
                                continue;
                            }
                        }
                        // The satellite's own acceptance verbs: its daemon answers them,
                        // for the verified operator app only.
                        if let Some(reply) = activity_query_reply(&msg, trust, answer_check.clone(), &hub) {
                            let _ = targeted_tx.send(reply);
                            continue;
                        }
                        if let Some(reply) = approvals_switch_reply(
                            &msg,
                            trust,
                            answer_check.clone(),
                            &hub,
                            &session_mgr,
                            &conn_key,
                            &targeted_tx,
                        ) {
                            let _ = targeted_tx.send(reply);
                            continue;
                        }
                        if let Some(reply) = decisions_switch_reply(
                            &msg,
                            trust,
                            answer_check.clone(),
                            &hub,
                            &session_mgr,
                            &decisions,
                            &broadcast_tx,
                            &conn_key,
                            &targeted_tx,
                        ) {
                            let _ = targeted_tx.send(reply);
                            continue;
                        }
                        if let Some(reply) = sessions_switch_reply(
                            &msg,
                            trust,
                            answer_check.clone(),
                            &hub,
                            &session_mgr,
                            &conn_key,
                            &targeted_tx,
                        ) {
                            let _ = targeted_tx.send(reply);
                            continue;
                        }
                        if let Some(reply) = perri_switch_reply(
                            &msg,
                            trust,
                            answer_check.clone(),
                            &hub,
                            &session_mgr,
                            &conn_key,
                            &targeted_tx,
                        ) {
                            let _ = targeted_tx.send(reply);
                            continue;
                        }
                        if let Some(reply) = perri_decisions_reply(
                            &msg,
                            trust,
                            answer_check.clone(),
                            &session_mgr,
                            &conn_key,
                            &targeted_tx,
                        ) {
                            let _ = targeted_tx.send(reply);
                            continue;
                        }
                        if let Some(reply) = super::perri_auto_verbs::reply(
                            &msg,
                            trust,
                            answer_check.clone(),
                            &session_mgr,
                            &conn_key,
                            &targeted_tx,
                        ) {
                            let _ = targeted_tx.send(reply);
                            continue;
                        }
                        if let Some(reply) = perri_run_reply(
                            &msg,
                            trust,
                            answer_check.clone(),
                            &session_mgr,
                            &conn_key,
                            &targeted_tx,
                        ) {
                            if let Some(reply) = reply {
                                let _ = targeted_tx.send(reply);
                            }
                            continue;
                        }
                        if let Some(reply) = hub.sharing().and_then(|s| {
                            s.reply(
                                &msg,
                                trust,
                                answer_check.clone(),
                                hub.relay(),
                                &conn_key,
                                &targeted_tx,
                            )
                        }) {
                            let _ = targeted_tx.send(reply);
                            continue;
                        }
                        if let Some(reply) = act_local_reply(
                            &msg,
                            trust,
                            answer_check.clone(),
                            hub.relay(),
                            hub.get().is_none(),
                            &conn_key,
                            &targeted_tx,
                        ) {
                            // Switching a focus off also drops the device messages
                            // queued there (they end "stopped on host").
                            if let (
                                ClientMsg::FocusDeviceSendSet { tag, open: false, .. },
                                ServerMsg::FocusDeviceGates { .. },
                            ) = (&msg, &reply)
                            {
                                session_mgr.lock().unwrap().drop_queued_device_messages(tag);
                            }
                            // An acceptance changed: the open decisions are
                            // stamped and broadcast again, so a work host sends
                            // (or stops sending) their cards to match.
                            if matches!(
                                (&msg, &reply),
                                (
                                    ClientMsg::DeviceActAccept { .. },
                                    ServerMsg::DeviceActAcceptances { .. }
                                )
                            ) {
                                let restamped = decisions.lock().unwrap().restamp_active();
                                for frame in restamped {
                                    let _ = broadcast_tx.send(frame);
                                }
                            }
                            let _ = targeted_tx.send(reply);
                            continue;
                        }
                        // A paired device's Act verbs (the confirm), scoped to its own record.
                        if let Some(h) = hub.get() {
                            if h.act_dispatch(&msg, trust, origin.ws_device(), &conn_key, &targeted_tx)
                                == Dispatched::Handled
                            {
                                continue;
                            }
                        }
                        // A paired device's Show of an offered picture (agent visuals):
                        // answered here (only an active iPhone or iPad is routed, any
                        // other paired device gets `not_allowed`), never by the generic
                        // routed read. Every other peer meets `network_policy` or the
                        // refusal in `handle_client_msg`.
                        if trust == PeerTrust::Paired && matches!(msg, ClientMsg::VisualShow { .. }) {
                            crate::ipc::visual_relay::handle(
                                &msg,
                                &crate::ipc::visual_relay::Asker {
                                    trust,
                                    device_id: origin.ws_device(),
                                    conn_key: &conn_key,
                                },
                                hub.get().map(|h| &**h),
                                &|tag| primary_read_decision(&session_mgr, &sensitive, tag).is_ok(),
                                &targeted_tx,
                                std::time::Instant::now(),
                            );
                            continue;
                        }
                        // Client diagnostics: a paired iPhone's or iPad's snapshot is
                        // judged and stored under the connection's own device id; the
                        // Mac app and the operator's CLI read it and get `not_allowed`
                        // for a report. Any other peer meets its refusal below.
                        if matches!(
                            msg,
                            ClientMsg::ClientDiagnosticsReport { .. }
                                | ClientMsg::ClientDiagnosticsGet { .. }
                        ) {
                            let store = hub.client_diag();
                            let registry = hub.get().map(|h| h.registry());
                            let now = std::time::Instant::now();
                            let handled = match origin.ws_device() {
                                Some(_) => crate::ipc::client_diag::dispatch(
                                    &msg,
                                    trust,
                                    origin.ws_device(),
                                    registry.map(|r| &**r),
                                    store,
                                    &targeted_tx,
                                    now,
                                ),
                                None => crate::ipc::client_diag::handle_local(
                                    &msg,
                                    trust,
                                    registry.map(|r| &**r),
                                    store,
                                    &targeted_tx,
                                    now,
                                ),
                            };
                            if handled == Dispatched::Handled {
                                continue;
                            }
                        }
                        // A paired device's report of the interface version it drew
                        // (A2UI Observe), recorded under its own device id; outside Act.
                        // Guarded first so no other frame takes the session lock here.
                        if matches!(msg, ClientMsg::DescribedInterfaceDrawn { .. })
                            && matches!((trust, origin.ws_device()), (PeerTrust::Paired, Some(_)))
                        {
                            let registry = session_mgr.lock().unwrap().pane_registry();
                            if crate::ipc::drawn_reports::dispatch(
                                &msg,
                                trust,
                                origin.ws_device(),
                                &conn_key,
                                &sensitive,
                                registry.as_ref(),
                                std::time::Instant::now(),
                            ) == Dispatched::Handled
                            {
                                continue;
                            }
                        }
                        // Pairing and device administration (see `DeviceHub::dispatch`).
                        match hub.get() {
                            Some(h) => match h.dispatch_on(&msg, trust, origin.ws_device(), origin.is_secure(), origin.admitted_token(), &conn_key, &targeted_tx) {
                                Dispatched::Handled => continue,
                                Dispatched::Unpaired => {
                                    replay_messages(&mut writer, [ServerMsg::DeviceUnpaired]).await;
                                    break Ok(());
                                }
                                Dispatched::NotHandled => {}
                            },
                            // A satellite has no registry: its local clients' admin verbs
                            // go up the uplink (answered `server_unreachable` when it is down).
                            // Apple TVs are approved, and their levels set, on the primary:
                            // a satellite says so.
                            None if !trust.is_network() && is_tv_admin_verb(&msg) => {
                                let reason = match msg {
                                    ClientMsg::DeviceTvSetLevel { .. }
                                    | ClientMsg::DeviceTvProfile { .. } => "tv_levels_on_primary",
                                    _ => "tv_on_primary",
                                };
                                let _ = targeted_tx.send(ServerMsg::DeviceAdminError {
                                    request_id: device_admin_request_id(&msg),
                                    reason: reason.to_string(),
                                });
                                continue;
                            }
                            // Names are the primary's: never relayed up the uplink.
                            None if !trust.is_network() && matches!(msg, ClientMsg::DeviceRename { .. }) => {
                                let _ = targeted_tx.send(ServerMsg::DeviceAdminError {
                                    request_id: device_admin_request_id(&msg),
                                    reason: "rename_on_primary".to_string(),
                                });
                                continue;
                            }
                            None if !trust.is_network() && is_device_admin_verb(&msg) => {
                                match hub.relay() {
                                    Some(relay) => relay.relay_verb(msg, &conn_key, &targeted_tx),
                                    None => {
                                        let _ = targeted_tx.send(ServerMsg::DeviceAdminError {
                                            request_id: device_admin_request_id(&msg),
                                            reason: "devices_unavailable".to_string(),
                                        });
                                    }
                                }
                                continue;
                            }
                            None => {}
                        }
                        // A routable read that names a host goes to that satellite,
                        // after the requesting peer's own refusal rules (FND-1) ran.
                        if let Some(host) = client_host(&msg) {
                            let refused = trust.is_network() && refuse_for_network(&msg, &sensitive);
                            if !refused {
                                if let Some(refusal) = crate::ipc::router::refusal_for_trust(trust, &msg) {
                                    let _ = targeted_tx.send(refusal);
                                    continue;
                                }
                                let routed = match hub.get() {
                                    Some(h) => h.router().route_for_device(
                                        host,
                                        msg.clone(),
                                        &targeted_tx,
                                        &conn_key,
                                        std::time::Instant::now(),
                                        // Display only (slice 3): which paired device asked.
                                        origin.ws_device().filter(|_| trust == PeerTrust::Paired),
                                    ),
                                    None => Routed::Unavailable(HostUnavailableReason::NotConnected),
                                };
                                if let Routed::Unavailable(reason) = routed {
                                    let _ = targeted_tx.send(ServerMsg::HostUnavailable {
                                        host: host.to_string(),
                                        reason,
                                    });
                                }
                                if routed != Routed::NotRoutable {
                                    continue;
                                }
                            }
                        }
                        handle_client_msg(msg, trust, origin.info(), answer_check, &sensitive, &conn_key, &claimed_id, &session_mgr, &targeted_tx, &broadcast_tx, &perri_state_dir, &decisions, &held_mother_jobs, cap.as_ref(), &terminals);
                    }
                    Err(_) => {
                        // Client disconnected.
                        break Ok(());
                    }
                }
            }
        }
    };

    // ── Cleanup ───────────────────────────────────────────────────────────────

    reader_task.abort();
    forwarder.abort();
    if let Some(watch) = attach_watch {
        watch.abort();
    }
    debug!(
        claimed_id,
        conn_key, "client handler exiting; detaching sessions"
    );
    // A pairing a satellite relayed for this client never outlives it either.
    if let Some(relay) = hub.relay() {
        relay.drop_connection(&conn_key);
    }
    // A pairing never outlives the window or command that shows its code.
    if let Some(h) = hub.get() {
        h.drop_connection(&conn_key);
        // What this connection asked a satellite for, and (for an uplink) the
        // host itself: its requests, and every pairing it relayed, end here.
        h.router().drop_requester(&conn_key);
        if let Some((name, conn_id)) = &uplink {
            // The host is gone (or revoked, which closes its socket): what it
            // published is not replayed to a later subscriber. A replaced
            // uplink leaves the newer one's frames alone.
            if let PeerOrigin::Ws { admitted, .. } = &origin {
                admitted.release();
            }
            if h.router().unregister(name, *conn_id) {
                purge_host_retained(&retained, name, keeps_perri_device(h.registry(), name));
                h.host_disconnected(name);
            }
        }
    }
    {
        let mut mgr = session_mgr.lock().unwrap();
        mgr.on_client_disconnect(&conn_key);
    }
    if is_operator {
        decisions.lock().unwrap().remove_operator(&conn_key);
    }
    // What the app last said about the operator goes with its connection; if that
    // leaves every remaining app `away`, open decisions are re-broadcast (S7a).
    let presence_frames = decisions.lock().unwrap().drop_presence(&conn_key);
    for frame in presence_frames {
        let _ = broadcast_tx.send(frame);
    }
    // A closed connection's demand for the author's PR list goes with it.
    if let Some(board) = session_mgr.lock().unwrap().authored_prs() {
        board.remove(&conn_key);
    }
    if let Some(broker) = &broker {
        broker.app_disconnected(&conn_key);
    }
    if let Some(cap) = &cap {
        unregister_operator(&terminals, cap, &conn_key);
    }
    drop(terminal_stream_tx);

    result
}

// ── broadcast queue and resume ────────────────────────────────────────────────

/// What a connection takes from the broadcast channel; changed by a later
/// `Subscribe`.
struct BroadcastFilter {
    topics: Vec<Topic>,
    presents_approvals: bool,
}

/// Is `topic`'s traffic something a connection subscribed to `topics` is sent?
/// (`Model` is only for a client that names it, like its frames.)
fn topic_wanted(topics: &[Topic], topic: &Topic) -> bool {
    match topic {
        Topic::Model => wants_model(topics),
        other => subscribed(topics, other.clone()),
    }
}

/// A frame as the connection is written it, or `None` if it is not sent:
/// the topic filter, then the trust gate, exactly as the live path applies
/// them, then its topic number as a `seq`.
fn broadcast_bytes(
    stamped: Stamped,
    topics: &[Topic],
    presents_approvals: bool,
    trust: PeerTrust,
    sensitive: &SensitiveTags,
    viewer: Viewer<'_>,
) -> Option<Vec<u8>> {
    let Stamped { seq, msg } = stamped;
    if !deliver_broadcast(&msg, topics, presents_approvals) {
        return None;
    }
    let topic = msg.topic();
    // The host's facts are read before the trust gate clears them.
    let facts = decision_facts_of(&msg);
    let msg = outbound(trust, msg, sensitive)?;
    let msg = for_satellite(msg, trust, viewer.device);
    let msg = without_operator_presence(msg, trust);
    let msg = for_device_kind(msg, trust, viewer)?;
    let msg = with_you_may_answer(msg, facts, trust, viewer);
    // A frame the gate turned into something else is not the numbered one.
    let seq = seq.filter(|_| msg.topic() == topic);
    match encode_with_seq(&msg, seq) {
        Ok(bytes) => Some(bytes),
        Err(e) => {
            warn!("serialise error: {e}");
            None
        }
    }
}

/// Write one queued item: a frame as the connection is sent it (see
/// [`broadcast_bytes`]) or a `Gap`, in the place of what the queue dropped.
async fn write_queued<W>(
    writer: &mut W,
    queued: Queued,
    (topics, presents_approvals): (&[Topic], bool),
    (trust, sensitive, viewer): (PeerTrust, &SensitiveTags, Viewer<'_>),
    conn: &str,
) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    let bytes = match queued {
        // Trust gate first: a network peer never gets a sensitive frame,
        // whatever its topic list says.
        Queued::Frame(stamped) => broadcast_bytes(
            stamped,
            topics,
            presents_approvals,
            trust,
            sensitive,
            viewer,
        ),
        Queued::Gap(gap) => {
            outbound(trust, gap, sensitive).and_then(|gap| serde_json::to_vec(&gap).ok())
        }
    };
    match bytes {
        Some(bytes) => write_outbound(writer, &bytes, conn).await,
        None => Ok(()),
    }
}

/// What a `Subscribe.resume` came to.
#[derive(Default)]
struct ResumePlan {
    /// The frames the rings hold after the numbers the client named, per topic
    /// in order.
    frames: Vec<Stamped>,
    /// The topics whose ring reached back far enough: their frames are in
    /// `frames`, so their retained snapshots are not sent.
    covered: HashSet<Topic>,
    /// Per covered topic, the last number replayed (or the client's own): a
    /// live frame at or below it is the same one and is dropped.
    high_water: BTreeMap<Topic, u64>,
    /// A `Gap` per topic the ring could not reach back to.
    gaps: Vec<ServerMsg>,
}

/// Was this retained frame's topic replayed from its ring?
fn covered_by_resume(covered: &HashSet<Topic>, msg: &ServerMsg) -> bool {
    msg.topic().is_some_and(|t| covered.contains(&t))
}

/// What a client's `Subscribe` asked to resume.
#[derive(Default)]
struct ResumeRequest {
    /// Per topic, the last number the client saw.
    after: BTreeMap<Topic, u64>,
    /// The daemon run those numbers were given under, if the client says.
    epoch: Option<u64>,
}

/// The numbers a `Gap` names for a client whose last number is `after` on a
/// topic whose last number is `latest`: what it has not seen (from the first
/// number when its own is from another run), never backwards (`from <= to`).
fn gap_bounds(after: u64, latest: u64) -> (u64, u64) {
    let from = if after > latest { 1 } else { after + 1 };
    (from.min(latest), latest)
}

fn plan_resume(
    seq: &SeqHub,
    request: &ResumeRequest,
    topics: &[Topic],
    view: ReplayView,
) -> ResumePlan {
    let mut plan = ResumePlan::default();
    // Numbers given under another run of the daemon mean nothing here, whatever
    // they are: not covered, so each topic gets its snapshot and a `Gap`.
    let foreign_run = request.epoch.is_some_and(|epoch| epoch != seq.epoch());
    // What one resume may have replayed: past it a topic is a snapshot and a `Gap`.
    let mut budget = if view == ReplayView::Full {
        RESUME_BUDGET_LOCAL
    } else {
        RESUME_BUDGET_NETWORK
    };
    for (topic, &after) in &request.after {
        if !topic.is_sequenced() || !topic_wanted(topics, topic) {
            continue;
        }
        let gap = |after: u64, latest: u64, reason: GapReason| {
            let (from, to) = gap_bounds(after, latest);
            ServerMsg::Gap {
                topic: topic.clone(),
                host: None,
                from,
                to,
                reason,
            }
        };
        if foreign_run {
            plan.gaps
                .push(gap(0, seq.latest(topic), GapReason::DaemonRestarted));
            continue;
        }
        match seq.replay_within(topic, after, view, budget) {
            (Replay::Messages(frames), used) => {
                budget = budget.saturating_sub(used);
                let last = frames.last().and_then(|f| f.seq).unwrap_or(after);
                plan.covered.insert(topic.clone());
                plan.high_water.insert(topic.clone(), last.max(after));
                plan.frames.extend(frames);
            }
            (Replay::Exceeded { latest, .. }, _) => {
                plan.gaps
                    .push(gap(after, latest, GapReason::ReplayWindowExceeded))
            }
        }
    }
    plan
}

/// What a connection's bounded queue carries.
enum Queued {
    Frame(Stamped),
    /// What the queue dropped, written where the dropped frames would have been.
    Gap(ServerMsg),
}

/// Is the queue below half full again?
fn queue_drained(queue: &mpsc::Sender<Queued>) -> bool {
    CLIENT_QUEUE_CAP - queue.capacity() < CLIENT_QUEUE_RESUME_BELOW
}

/// What the forwarder shares with its connection.
struct ForwardCtl {
    filter: Arc<Mutex<BroadcastFilter>>,
    dropping: Arc<AtomicBool>,
    drained: Arc<Notify>,
    /// How many frames of its receiver the task has got through (queued,
    /// dropped or filtered out; a lag counts what it skipped): the connection
    /// waits on it, before a reply, for the frames published ahead of the reply.
    processed: watch::Sender<u64>,
    /// Only for a local client (the operator's app, a local process): told when
    /// a frame with no topic could not be queued. Such a frame (an approval, a
    /// reply to a request) is in no `Gap`, and dropping it silently would leave
    /// the app wrong with nothing to say so, so the connection is closed instead;
    /// reconnecting replays what it needs.
    close_local: Option<Arc<Notify>>,
}

/// Move a connection's broadcast frames into its bounded queue.
///
/// When the queue is full the connection starts *dropping*: every frame is
/// dropped (and remembered, per topic) until the queue is below half full
/// again, then one `Gap { client_slow }` per topic goes into the queue, ahead of
/// whatever comes next. So a client reads what was queued, then the `Gap`, then
/// frames numbered after it: nothing it is sent in between falls inside the
/// range the `Gap` names.
async fn forward_broadcasts(
    mut rx: broadcast::Receiver<Stamped>,
    queue: mpsc::Sender<Queued>,
    ctl: ForwardCtl,
    mut high_water: BTreeMap<Topic, u64>,
    mut seen: BTreeMap<Topic, u64>,
    seq: Arc<SeqHub>,
) {
    // `seen` is the last number seen per topic (whether or not it is wanted), so
    // what a lag skipped can be named.
    let mut log = DropLog::default();
    let mut dropping = false;
    let ForwardCtl {
        filter,
        dropping: dropping_flag,
        drained,
        processed,
        close_local,
    } = ctl;
    // A frame with no number that cannot be queued: a local client is closed (see
    // `ForwardCtl::close_local`), any other remembers it was dropped.
    let unsequenced_dropped = |log: &mut DropLog| -> bool {
        match &close_local {
            Some(close) => {
                warn!("a frame with no topic could not be queued for a slow local client; closing its connection");
                close.notify_one();
                false
            }
            None => {
                log.record_unsequenced();
                true
            }
        }
    };
    // Remember a frame dropped for want of room. `false`: the connection is to
    // be closed (see `unsequenced_dropped`). A numbered frame is its number; a
    // `Gap` (the sequencer lost frames, see `SeqHub::lost_frames`) is the range
    // it names, under its own topic, to be reported in the `client_slow` `Gap`
    // that follows; anything else has no number to name.
    let note_dropped = |dropped: &Stamped, log: &mut DropLog| -> bool {
        match (dropped.seq, dropped.msg.topic(), &dropped.msg) {
            (Some(n), Some(t), _) => log.record(t, n),
            (
                _,
                _,
                ServerMsg::Gap {
                    topic, from, to, ..
                },
            ) => log.record_range(topic.clone(), *from, *to),
            _ => return unsequenced_dropped(log),
        }
        true
    };
    // Queue the `Gap`s and stop dropping. `false`: the connection is gone.
    let flush = |log: &mut DropLog, dropping: &mut bool| -> bool {
        let unsequenced = log.unsequenced();
        for gap in log.take_gaps() {
            if matches!(
                queue.try_send(Queued::Gap(gap)),
                Err(mpsc::error::TrySendError::Closed(_))
            ) {
                return false;
            }
        }
        if unsequenced > 0 {
            debug!(
                unsequenced,
                "frames with no topic were dropped for a slow client"
            );
        }
        *dropping = false;
        dropping_flag.store(false, Ordering::Relaxed);
        true
    };
    loop {
        let stamped = tokio::select! {
            _ = queue.closed() => return,
            _ = drained.notified(), if dropping => {
                if queue_drained(&queue) && !flush(&mut log, &mut dropping) {
                    return;
                }
                continue;
            }
            received = rx.recv() => match received {
                Ok(stamped) => stamped,
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    seq.note_lagged();
                    // Frames were lost before this task saw them: whatever the
                    // topics this connection follows have published since the
                    // last number seen may be among them.
                    {
                        let f = filter.lock().unwrap();
                        for (topic, last) in seen.iter_mut() {
                            let latest = seq.latest(topic);
                            if latest > *last && topic_wanted(&f.topics, topic) {
                                log.record_range(topic.clone(), *last + 1, latest);
                            }
                            *last = (*last).max(latest);
                        }
                    }
                    if !log.is_empty() {
                        dropping = true;
                        dropping_flag.store(true, Ordering::Relaxed);
                        if queue_drained(&queue) && !flush(&mut log, &mut dropping) {
                            return;
                        }
                    }
                    processed.send_modify(|got| *got += skipped);
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => return,
            },
        };
        'frame: {
            let topic = stamped.msg.topic();
            if let (Some(n), Some(t)) = (stamped.seq, &topic) {
                let last = seen.entry(t.clone()).or_insert(0);
                *last = (*last).max(n);
            }
            {
                let f = filter.lock().unwrap();
                if !deliver_broadcast(&stamped.msg, &f.topics, f.presents_approvals) {
                    break 'frame;
                }
            }
            // The same frame the resume replay already carried.
            if let (Some(n), Some(t)) = (stamped.seq, &topic) {
                if high_water.get(t).is_some_and(|hw| n <= *hw) {
                    break 'frame;
                }
                high_water.remove(t);
            }
            if dropping && queue_drained(&queue) && !flush(&mut log, &mut dropping) {
                return;
            }
            if dropping {
                if !note_dropped(&stamped, &mut log) {
                    return;
                }
                break 'frame;
            }
            match queue.try_send(Queued::Frame(stamped)) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(Queued::Frame(dropped))) => {
                    dropping = true;
                    dropping_flag.store(true, Ordering::Relaxed);
                    if !note_dropped(&dropped, &mut log) {
                        return;
                    }
                }
                Err(mpsc::error::TrySendError::Full(Queued::Gap(_))) => {}
                Err(mpsc::error::TrySendError::Closed(_)) => return,
            }
        }
        processed.send_modify(|got| *got += 1);
    }
}

/// A retained frame as a local peer is replayed it: `may_receive` has already
/// said yes, and only the verified Mac app is replayed Slack rows (the same
/// rule as [`outbound`], which this replay path does not go through).
fn local_replay(trust: PeerTrust, msg: ServerMsg) -> ServerMsg {
    if trust == PeerTrust::OperatorApp {
        msg
    } else {
        without_slack_rows(msg)
    }
}

/// Serialize and write each message in order, best-effort: a message that
/// fails to serialize (or serializes to nothing) is skipped rather than
/// aborting the rest of the replay, and a write failure is swallowed — the
/// client will find out on its next read once the socket is actually down.
/// Shared by the Layout and Activity replay blocks in `handle_client`, which
/// both push an ordered batch of `ServerMsg`s to a freshly (re)connected
/// client before entering the main loop.
async fn replay_messages<W>(writer: &mut W, messages: impl IntoIterator<Item = ServerMsg>)
where
    W: AsyncWrite + Unpin,
{
    for msg in messages {
        let bytes = serde_json::to_vec(&msg).unwrap_or_default();
        if !bytes.is_empty() {
            let _ = write_outbound(writer, &bytes, "replay").await;
        }
    }
}

/// A client-supplied string made safe to put in a log line: no newlines or
/// invisible characters, and bounded.
fn log_safe(s: &str) -> String {
    let clean = crate::approvals::audit::sanitize_string(s);
    let mut out: String = clean
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if out.len() > 256 {
        let mut cut = 256;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
    }
    out
}

/// The `type` of a client frame, safe to log; never its content.
fn frame_type(bytes: &[u8]) -> String {
    serde_json::from_slice::<serde_json::Value>(bytes)
        .ok()
        .and_then(|v| v.get("type").and_then(|t| t.as_str().map(log_safe)))
        .unwrap_or_else(|| "unreadable".to_owned())
}

/// A run frame only a connection that holds the operator cap may be written
/// (everything of Run Command but `RunCommandRefused`, the answer a peer
/// without the cap gets).
fn is_operator_only_run_frame(msg: &ServerMsg) -> bool {
    matches!(
        msg,
        ServerMsg::CommandOffers { .. }
            | ServerMsg::RunCommandStarted { .. }
            | ServerMsg::RunCommandOutput { .. }
            | ServerMsg::RunCommandFinished { .. }
            | ServerMsg::RunCommandSnapshotBegin { .. }
            | ServerMsg::RunCommandSnapshotRun { .. }
            | ServerMsg::RunCommandSnapshotEnd { .. }
            | ServerMsg::RunCommandRunError { .. }
    )
}

/// Write one server frame. A frame over [`MAX_FRAME_LEN`] cannot be carried:
/// it is dropped with a warning and the connection stays up. (Treating it as a
/// write failure would close the connection, and the client would reconnect
/// and be replayed the same retained frame.) `Err` means the socket itself failed.
async fn write_outbound<W>(writer: &mut W, bytes: &[u8], conn: &str) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    if bytes.len() > MAX_FRAME_LEN {
        warn!(
            conn,
            len = bytes.len(),
            max = MAX_FRAME_LEN,
            "dropping an oversized server frame"
        );
        return Ok(());
    }
    write_frame(writer, bytes).await
}

/// Answer a take-back or remove of a queued message. Only the verified Mac
/// app, with the connection's nonce from a process still verified (checked by
/// the caller), changes a queue; anyone else changes nothing and is answered
/// `not_allowed` with no content. The log carries a code, the connection key,
/// the trust class and the pid, never the message, its text or its images.
fn answer_queue_verb(
    verb: QueueVerb,
    (tag, id, request_id): (String, String, String),
    trust: PeerTrust,
    answer_check: Option<Result<(), String>>,
    (conn_key, peer): (&str, Option<&PeerInfo>),
    session_mgr: &Arc<Mutex<SessionManager>>,
    targeted_tx: &mpsc::UnboundedSender<ServerMsg>,
) {
    let allowed = trust == PeerTrust::OperatorApp && matches!(answer_check, Some(Ok(())));
    let (code, text, images) = if allowed {
        let answer = session_mgr.lock().unwrap().queue_verb(&tag, &id, verb);
        (answer.code, answer.text, answer.images)
    } else {
        debug!(
            conn_key,
            ?trust,
            peer_pid = peer.map(|p| p.pid),
            code = "not_allowed",
            "session queue verb refused"
        );
        (QueueResultCode::NotAllowed, None, Vec::new())
    };
    let _ = targeted_tx.send(ServerMsg::SessionQueueResult {
        tag,
        request_id,
        id,
        code,
        text,
        images,
    });
}

/// What a connection's **targeted** queue writes for `msg`: for a paired
/// device, an approval card as the router put it there (its one way out, after
/// the router's own Act checks: a card reaches no other connection's queue) and
/// the outcome of a watch pairing it asked for (`DeviceActPairWatch`; the
/// pairing table writes only to the issuer); every other frame through
/// `outbound`. The watch's HTTP attach and action use the same.
pub(super) fn targeted_outbound(
    trust: PeerTrust,
    msg: ServerMsg,
    sensitive: &SensitiveTags,
) -> Option<ServerMsg> {
    let is_card_for_device = trust == PeerTrust::Paired
        && matches!(
            msg,
            ServerMsg::SessionApprovalCard { .. } | ServerMsg::DeviceDecisionCard { .. }
        );
    let is_watch_pair_outcome =
        trust == PeerTrust::Paired && matches!(msg, ServerMsg::DevicePairOutcome { .. });
    // A picture, or the reason there is none, for the one paired device that
    // asked (the router put it here after its own checks). The device's kind
    // is judged where the frame is written (`for_device_kind`).
    let is_visual_for_device = trust == PeerTrust::Paired
        && matches!(
            msg,
            ServerMsg::VisualData { .. } | ServerMsg::VisualUnavailable { .. }
        );
    // The answer to a paired device's own `client_diagnostics_report`: a class
    // of `LocalOnly` (never broadcast, never uplinked), written only to the
    // connection that reported, because `client_diag::dispatch` put it on that
    // connection's own targeted queue.
    let is_diag_result_for_device =
        trust == PeerTrust::Paired && matches!(msg, ServerMsg::ClientDiagnosticsResult { .. });
    // A drafted review's text (or why not), or what a new session can be
    // started with, for the one Act device that asked: the router put it here
    // after its own Act, acceptance and host checks.
    let is_read_answer_for_device = trust == PeerTrust::Paired
        && matches!(
            msg,
            ServerMsg::PerriReviewText { .. } | ServerMsg::NewSessionOptions { .. }
        );
    if is_card_for_device
        || is_watch_pair_outcome
        || is_visual_for_device
        || is_diag_result_for_device
        || is_read_answer_for_device
    {
        Some(msg)
    } else {
        outbound(trust, msg, sensitive)
    }
}

// ── client command dispatch ──────────────────────────────────────────────────────

/// `conn_key` is the server-minted UUID for this connection (not the
/// client-supplied `client_id` from the Hello frame, which is `client_id`:
/// identification for "select this focus in that client", never a credential).
///
/// Eight shared-state handles, one per subsystem this dispatch touches —
/// matches the existing precedent on `McpSharedState::new` (ten arguments,
/// same allowance) rather than introducing a bundling struct for a single
/// internal dispatch function.
#[allow(clippy::too_many_arguments)]
fn handle_client_msg(
    msg: ClientMsg,
    trust: PeerTrust,
    peer: Option<&PeerInfo>,
    answer_check: Option<Result<(), String>>,
    sensitive: &SensitiveTags,
    conn_key: &str,
    client_id: &str,
    session_mgr: &Arc<Mutex<SessionManager>>,
    targeted_tx: &mpsc::UnboundedSender<ServerMsg>,
    broadcast_tx: &broadcast::Sender<ServerMsg>,
    perri_state_dir: &Path,
    decisions: &Arc<Mutex<DecisionRegistry>>,
    held_mother_jobs: &HeldMotherJobs,
    cap: Option<&OperatorCap>,
    terminals: &Arc<Mutex<TerminalManager>>,
) {
    // A paired device reads one of this daemon's own conversations only when
    // the one decision both paths use says so (`device_read`): a refused
    // attach is told so, typed and with its reason; a refused activity or
    // model read gets the network refusal, as a satellite answers it.
    if trust == PeerTrust::Paired && client_host(&msg).is_none() {
        if let Some(requested) = conversation_read_tag(&msg) {
            if let Err(refusal) = primary_read_decision(session_mgr, sensitive, requested) {
                if matches!(msg, ClientMsg::SessionAttach { .. }) {
                    let _ = targeted_tx.send(refusal.frame(requested, None));
                } else {
                    refuse_over_network(&msg, targeted_tx);
                }
                return;
            }
        }
    }
    // Default-deny for network peers (see `peer::refuse_for_network`): anything
    // but an explicitly allowed read-only request changes nothing.
    if trust.is_network() && refuse_for_network(&msg, sensitive) {
        log_network_model_refusal(&msg, session_mgr, sensitive);
        log_network_task_refusal(&msg, session_mgr, sensitive);
        audit_fred_archive_refusal(&msg, trust);
        if matches!(msg, ClientMsg::MotherNoticeSettingsSet { .. }) {
            let engine = session_mgr.lock().unwrap().notice_engine();
            if let Some(engine) = engine {
                engine.audit_settings_refused("network");
            }
        }
        // A terminal verb over the network is audited too (before the reply).
        if let Some(op) = terminal::op_of(&msg) {
            lock_terminals(terminals).audit_refused(
                TerminalRefusalChannel::Tcp,
                op,
                Some("requires_secure_connection"),
                terminal::terminal_id_of(&msg),
                None,
                None,
            );
        }
        // So is a run verb (before the reply): the command is never recorded.
        match &msg {
            ClientMsg::RunCommandStart { tag, gesture, .. } => {
                lock_terminals(terminals).audit_run_refused(
                    TerminalRefusalChannel::Tcp,
                    Some(tag),
                    "requires_secure_connection",
                    Some(*gesture),
                    None,
                    None,
                );
            }
            ClientMsg::RunCommandStop { .. }
            | ClientMsg::RunCommandRefusalReport { .. }
            | ClientMsg::CommandOffersSetEnabled { .. } => {
                lock_terminals(terminals).audit_run_refused(
                    TerminalRefusalChannel::Tcp,
                    None,
                    "requires_secure_connection",
                    None,
                    None,
                    None,
                );
            }
            _ => {}
        }
        // An attempt to answer a permission request over the network is a
        // security event: it is logged before the peer is told no.
        if let ClientMsg::ApprovalAnswer { request_id, .. } = &msg {
            refuse_approval_answer(
                session_mgr.lock().unwrap().approvals().cloned(),
                targeted_tx,
                request_id.clone(),
                AnswerRefusal::RequiresSecureConnection,
                network_refusal_reply(&msg),
                peer_json(trust, peer),
            );
            return;
        }
        // Revoking a session rule is likewise logged before the peer is told no.
        if let ClientMsg::ApprovalRevokeSessionRule { .. } = &msg {
            let tx = targeted_tx.clone();
            let reply = network_refusal_reply(&msg);
            audit_refusal_then(
                session_mgr.lock().unwrap().approvals().cloned(),
                None,
                AnswerRefusal::RequiresSecureConnection.as_str(),
                peer_json(trust, peer),
                None,
                Some("revoke_session_rule".to_string()),
                move || {
                    let _ = tx.send(reply);
                },
            );
            return;
        }
        // So are the persisted-rule verbs (AP6): logged before the peer is told no.
        let rules_control = match &msg {
            ClientMsg::ApprovalRemoveRule { .. } => Some("remove_rule"),
            ClientMsg::ApprovalRulesKeep { .. } => Some("keep_rules"),
            ClientMsg::ApprovalRulesDiscard { .. } => Some("discard_rules"),
            _ => None,
        };
        if let Some(control) = rules_control {
            let tx = targeted_tx.clone();
            let reply = network_refusal_reply(&msg);
            audit_refusal_then(
                session_mgr.lock().unwrap().approvals().cloned(),
                None,
                AnswerRefusal::RequiresSecureConnection.as_str(),
                peer_json(trust, peer),
                None,
                Some(control.to_string()),
                move || {
                    let _ = tx.send(reply);
                },
            );
            return;
        }
        log_authored_pr_refusal(&msg, "requires_secure_connection");
        refuse_over_network(&msg, targeted_tx);
        return;
    }

    match msg {
        ClientMsg::Ping => {
            let _ = targeted_tx.send(ServerMsg::Pong);
        }

        // Terminal panes: operator app only (see `handle_terminal_msg`).
        msg @ (ClientMsg::TerminalOpenLocal { .. }
        | ClientMsg::TerminalAttach { .. }
        | ClientMsg::TerminalDetach { .. }
        | ClientMsg::TerminalInput { .. }
        | ClientMsg::TerminalResize { .. }
        | ClientMsg::TerminalClose { .. }
        | ClientMsg::TerminalRestart { .. }
        | ClientMsg::TerminalKeepAlive { .. }
        | ClientMsg::TerminalRefusalReport { .. }
        // Command staging: the user's removals and the app's insert report.
        // Operator app only; none of them writes to a terminal.
        | ClientMsg::TerminalStagingInserted { .. }
        | ClientMsg::TerminalStagingRemove { .. }
        | ClientMsg::TerminalStagingClear { .. }
        | ClientMsg::TerminalStagingSetEnabled { .. }
        | ClientMsg::TerminalStagingSetGlobal { .. }
        | ClientMsg::TerminalStagingUiEvent { .. }) => {
            handle_terminal_msg(msg, cap, peer, conn_key, terminals, targeted_tx);
        }

        // Run Command: operator app only (see `handle_run_msg`).
        msg @ (ClientMsg::RunCommandStart { .. }
        | ClientMsg::RunCommandStop { .. }
        | ClientMsg::RunCommandRefusalReport { .. }
        | ClientMsg::CommandOffersSetEnabled { .. }) => {
            handle_run_msg(msg, cap, peer, conn_key, terminals, targeted_tx);
        }

        // Remote shells: the vocabulary for anyone local; opening one and
        // answering its confirm sheet are the operator app's alone.
        // Which remote shells are open (metadata only): the restart guard asks.
        ClientMsg::TerminalRemoteSummaryRequest => {
            let _ = targeted_tx.send(lock_terminals(terminals).remote_summary_msg());
        }
        ClientMsg::RemoteShellTargetsRequest => {
            let paths = lock_terminals(terminals).ecs_paths().clone();
            let _ = targeted_tx.send(terminal::remote_request::remote_targets_msg(&paths));
        }
        msg @ (ClientMsg::RemoteShellOpen { .. } | ClientMsg::RemoteShellAnswer { .. }) => {
            handle_remote_shell_msg(msg, cap, peer, conn_key, terminals, targeted_tx);
        }

        // Environment tunnels (G2). Open, close and list from a local peer
        // (the person's click, not the asker, is the authority); answers and
        // policy reloads from the verified app alone.
        msg @ (ClientMsg::EnvTunnelOpen { .. }
        | ClientMsg::EnvTunnelClose { .. }
        | ClientMsg::EnvTunnelList
        | ClientMsg::EnvTunnelConfirmAnswer { .. }
        | ClientMsg::EnvPolicyReloadPreview
        | ClientMsg::EnvPolicyReloadConfirm { .. }) => {
            handle_env_access_msg(msg, trust, cap, peer, conn_key, terminals, targeted_tx);
        }

        // Agent follow: invite, stop, resume. Operator app only.
        msg @ (ClientMsg::TerminalFollowInvite { .. }
        | ClientMsg::TerminalFollowInviteStagingOnly { .. }
        | ClientMsg::TerminalFollowStop { .. }
        | ClientMsg::TerminalFollowResume { .. }
        | ClientMsg::TerminalSendSelection { .. }) => {
            handle_follow_msg(msg, cap, peer, conn_key, terminals, targeted_tx);
        }

        // Retired (R2): the daemon no longer hosts PTYs. The verbs still decode
        // (FND-1 ordinals stay stable) and are answered with a clear error.
        ClientMsg::PtySpawn { .. }
        | ClientMsg::PtyAttach { .. }
        | ClientMsg::PtyDetach { .. }
        | ClientMsg::PtyInput { .. }
        | ClientMsg::PtyResize { .. }
        | ClientMsg::PtyKill { .. }
        | ClientMsg::PtyList => {
            let _ = targeted_tx.send(ServerMsg::Error {
                message: PTY_HOST_REMOVED.to_owned(),
            });
        }

        // ── persistent session commands (protocol v3) ─────────────────────────
        ClientMsg::SessionSpawn {
            tag,
            agent_name,
            view_name,
            cwd,
            session_id,
            remote_control,
            no_codebase,
        } => {
            let (result, registry) = {
                let mut mgr = session_mgr.lock().unwrap();
                let result = mgr.spawn_session_requested(
                    tag.clone(),
                    agent_name,
                    view_name,
                    cwd,
                    session_id,
                    remote_control,
                    no_codebase,
                );
                (result, mgr.pane_registry())
            };
            match result {
                Ok(session_id) => {
                    // A fresh spawn re-seeds the layout (`init_focus`), which for a
                    // focus that owns a native pane, or keeps its tracker pane,
                    // replaces the tree a window may still hold. Tell every client
                    // the tree the daemon now has.
                    let tree = registry.and_then(|reg| reg.lock().unwrap().get(&tag).cloned());
                    if let Some(tree) = tree.filter(|tree| {
                        crate::mcp::views::tree::native_pane_for(&tag).is_some()
                            || crate::tracker::placement::has_tracker(tree)
                    }) {
                        let _ = broadcast_tx.send(ServerMsg::FocusLayout {
                            tag: tag.clone(),
                            tree,
                            focused_pane: None,
                        });
                    }
                    let _ = targeted_tx.send(ServerMsg::SessionSpawned { tag, session_id });
                }
                Err(e) => {
                    warn!(conn_key, %tag, "SessionSpawn failed: {e:#}");
                    let _ = targeted_tx.send(ServerMsg::Error {
                        message: format!("SessionSpawn failed: {e}"),
                    });
                }
            }
        }

        ClientMsg::SessionAttach { tag, .. } => {
            let result = {
                let mut mgr = session_mgr.lock().unwrap();
                if trust.is_network() {
                    mgr.attach_network(&tag, conn_key)
                } else {
                    mgr.attach(&tag, conn_key)
                }
            };
            if let Err(e) = result {
                let _ = targeted_tx.send(ServerMsg::Error {
                    message: format!("SessionAttach failed: {e}"),
                });
            }
        }

        ClientMsg::SessionDetach { tag, .. } => {
            let mut mgr = session_mgr.lock().unwrap();
            mgr.detach(&tag, conn_key);
        }

        ClientMsg::SessionSend {
            tag,
            text,
            images,
            client_ref,
        } => {
            let mut mgr = session_mgr.lock().unwrap();
            // A network peer never reaches here (`session_send` is refused for
            // it, see `peer::refused_for_network`). Kept as defense in
            // depth: if a network peer ever can write, withdraw the session's
            // Teri/Fred/Mother tools first. (Only a live session can be
            // written to, which also bounds how many tags this records.)
            if trust.is_network() && mgr.has_live_session(&tag) {
                sensitive.mark_network_driven(&tag);
            }
            if let Err(e) = mgr.send_typed_message(&tag, &text, &images, client_ref) {
                warn!(conn_key, %tag, "SessionSend error: {e}");
                let _ = targeted_tx.send(ServerMsg::Error {
                    message: format!("SessionSend failed: {e}"),
                });
            }
        }

        ClientMsg::ClosePane { tag, pane_id } => {
            let mgr = session_mgr.lock().unwrap();
            let Some(reg) = mgr.pane_registry() else {
                let _ = targeted_tx.send(ServerMsg::Error {
                    message: "ClosePane failed: no pane registry".into(),
                });
                return;
            };
            drop(mgr);
            let result = reg.lock().unwrap().close_tab(&tag, &pane_id);
            match result {
                Ok(tree) => {
                    // Same broadcast every layout mutation uses, so every client
                    // (each window, iOS) re-renders from the daemon's tree.
                    let _ = broadcast_tx.send(ServerMsg::FocusLayout {
                        tag,
                        tree,
                        focused_pane: None,
                    });
                }
                Err(e) => {
                    warn!(conn_key, %tag, %pane_id, "ClosePane refused: {}", e.code());
                    if e == crate::ipc::pane_registry::PaneError::TerminalProtected {
                        // A terminal pane closes by closing its terminal.
                        lock_terminals(terminals).audit_refused(
                            TerminalRefusalChannel::Ipc,
                            "close",
                            Some(e.code()),
                            None,
                            peer.map(|p| p.pid),
                            peer.map(|p| p.exe.display().to_string()),
                        );
                    }
                    let _ = targeted_tx.send(ServerMsg::Error {
                        message: format!("ClosePane failed: {}", e.code()),
                    });
                }
            }
        }

        ClientMsg::SessionQueueWatch { tag } => {
            let mut mgr = session_mgr.lock().unwrap();
            if let Err(e) = mgr.queue_watch(&tag, conn_key) {
                warn!(conn_key, %tag, "SessionQueueWatch error: {e}");
                let _ = targeted_tx.send(ServerMsg::Error {
                    message: format!("SessionQueueWatch failed: {e}"),
                });
            }
        }

        ClientMsg::SessionQueueTakeBack {
            tag,
            id,
            request_id,
            ..
        } => answer_queue_verb(
            QueueVerb::TakeBack,
            (tag, id, request_id),
            trust,
            answer_check,
            (conn_key, peer),
            session_mgr,
            targeted_tx,
        ),

        ClientMsg::SessionQueueRemove {
            tag,
            id,
            request_id,
            ..
        } => answer_queue_verb(
            QueueVerb::Remove,
            (tag, id, request_id),
            trust,
            answer_check,
            (conn_key, peer),
            session_mgr,
            targeted_tx,
        ),

        ClientMsg::SessionInterrupt { tag } => {
            let mut mgr = session_mgr.lock().unwrap();
            let (outcome, dropped) = mgr.interrupt_returning(&tag);
            // What Stop dropped goes back, text and all, to the operator app
            // that pressed it and watches this queue: nobody else gets texts.
            if trust == PeerTrust::OperatorApp
                && !dropped.typed.is_empty()
                && mgr.queue_watching(&tag, conn_key)
            {
                let _ = targeted_tx.send(ServerMsg::SessionQueueReturned {
                    tag: tag.clone(),
                    reason: "stopped".to_string(),
                    entries: dropped
                        .typed
                        .into_iter()
                        .map(|e| QueueReturnedEntry {
                            id: e.id,
                            text: e.text,
                            images: e.images,
                        })
                        .collect(),
                });
            }
            match outcome {
                Ok(crate::ipc::session_manager::InterruptOutcome::DiscardedHold) => {
                    // Said without content: what was held is gone, and nothing is sent after the sign-in.
                    let _ = targeted_tx.send(ServerMsg::Notification {
                        tag: tag.clone(),
                        level: crate::ipc::protocol::NotificationLevel::Info,
                        message: "Stopped: the message waiting for sign-in was discarded."
                            .to_string(),
                    });
                }
                Ok(_) => {}
                Err(e) => {
                    warn!(conn_key, %tag, "SessionInterrupt error: {e}");
                    let _ = targeted_tx.send(ServerMsg::Error {
                        message: format!("SessionInterrupt failed: {e}"),
                    });
                }
            }
        }

        ClientMsg::SessionControl { tag, action } => {
            let mut mgr = session_mgr.lock().unwrap();
            match action {
                SessionAction::Stop => mgr.stop(&tag),
                SessionAction::Restart => {
                    if let Err(e) = mgr.restart(&tag) {
                        warn!(conn_key, %tag, "SessionControl restart error: {e}");
                    }
                }
                SessionAction::NewSession => mgr.new_session(&tag),
            }
        }

        ClientMsg::SessionAnswerPermission { tag, .. } => {
            // Superseded by `ApprovalAnswer` (AP0b): refused for every peer, with
            // no side effect.
            debug!(conn_key, %tag, "SessionAnswerPermission refused: superseded by approval_answer");
            let _ = targeted_tx.send(ServerMsg::Error {
                message: ANSWER_PERMISSION_SUPERSEDED.to_string(),
            });
        }

        ClientMsg::ApprovalAnswer {
            request_id,
            decision,
            window_id,
            ..
        } => {
            let broker = session_mgr.lock().unwrap().approvals().cloned();
            let refused = |code: AnswerRefusal| ServerMsg::ApprovalAnswerRefused {
                request_id: request_id.clone(),
                code,
                outcome: None,
                reason: None,
            };
            // Only the verified Mac app answers for the human, and only with the
            // connection's nonce from a process still verified (checked by the
            // caller). Anything else changes nothing and is logged.
            let not_allowed = if trust != PeerTrust::OperatorApp {
                Some("not the verified Nostromo app".to_string())
            } else {
                match answer_check {
                    Some(Ok(())) => None,
                    Some(Err(why)) => Some(why),
                    None => Some("ApprovalAnswer refused: not checked".to_string()),
                }
            };
            if let Some(why) = not_allowed {
                let logged_id = log_safe(&request_id);
                warn!(conn_key, request_id = %logged_id, ?trust, peer_pid = peer.map(|p| p.pid), "ApprovalAnswer refused: {why}");
                let reply = refused(AnswerRefusal::NotOperatorApp);
                refuse_approval_answer(
                    broker,
                    targeted_tx,
                    request_id,
                    AnswerRefusal::NotOperatorApp,
                    reply,
                    peer_json(trust, peer),
                );
                return;
            }
            let Some(broker) = broker else {
                let _ = targeted_tx.send(refused(AnswerRefusal::UnknownRequest));
                return;
            };
            // Writing the answer to the session and the audit log is blocking I/O.
            let (tx, conn, peer) = (
                targeted_tx.clone(),
                conn_key.to_string(),
                peer_json(trust, peer),
            );
            tokio::task::spawn_blocking(move || {
                // Applied: the resolution is broadcast to every presenter, this one included.
                if let Some(refusal) =
                    broker.answer_or_refusal(&request_id, &decision, &window_id, &conn, peer)
                {
                    let _ = tx.send(refusal);
                }
            });
        }

        // The Approvals log (AP5): read-only, and only for the verified Mac app with the
        // connection's nonce. Anyone else is told no and nothing is read.
        ClientMsg::ApprovalsLogQuery {
            tag,
            outcome,
            since_ms,
            limit,
            cursor,
            request_id,
            ..
        } => {
            let broker = session_mgr.lock().unwrap().approvals().cloned();
            // Every refusal names the query it answers: the app drops one that does not.
            if !log_request_allowed(request_id.as_deref(), trust, answer_check, targeted_tx) {
                return;
            }
            // A time the clock cannot hold is a bad request, not "no filter".
            let since = match since_ms.map(chrono::DateTime::from_timestamp_millis) {
                Some(None) => {
                    let _ = targeted_tx.send(ServerMsg::ApprovalsLogRefused {
                        code: "bad_request".to_string(),
                        request_id: request_id.clone(),
                    });
                    return;
                }
                Some(Some(t)) => Some(t),
                None => None,
            };
            let Some(broker) = broker else {
                let _ = targeted_tx.send(ServerMsg::ApprovalsLogRefused {
                    code: "unavailable".to_string(),
                    request_id: request_id.clone(),
                });
                return;
            };
            let (tx, sensitive) = (targeted_tx.clone(), sensitive.clone());
            let refusal_id = request_id.clone();
            tokio::task::spawn_blocking(move || {
                let query = crate::approvals::audit::LogQuery {
                    tag,
                    outcome: outcome
                        .as_deref()
                        .and_then(crate::approvals::audit::OutcomeFilter::parse),
                    since,
                    limit: limit as usize,
                    cursor,
                };
                let reply = match broker.log_query(&query) {
                    Ok(page) => log_page_frame(page, &sensitive, request_id),
                    Err(crate::approvals::audit::LogError::BadCursor) => ServerMsg::ApprovalsLogRefused {
                        code: "bad_cursor".to_string(),
                        request_id: refusal_id,
                    },
                    Err(e) => {
                        warn!("approvals log query failed: {e}");
                        ServerMsg::ApprovalsLogRefused { code: "unavailable".to_string(), request_id: refusal_id }
                    }
                };
                let _ = tx.send(reply);
            });
        }

        ClientMsg::ApprovalsLogEntry { id, ts_ms, .. } => {
            let broker = session_mgr.lock().unwrap().approvals().cloned();
            if !log_request_allowed(None, trust, answer_check, targeted_tx) {
                return;
            }
            let Some(broker) = broker else {
                let _ = targeted_tx.send(ServerMsg::ApprovalsLogRefused {
                    code: "unavailable".to_string(),
                    request_id: None,
                });
                return;
            };
            let (tx, sensitive) = (targeted_tx.clone(), sensitive.clone());
            tokio::task::spawn_blocking(move || {
                let reply = match broker.log_entry(&id, ts_ms) {
                    Ok(detail) => ServerMsg::ApprovalsLogDetail {
                        id,
                        detail: detail.map(|d| {
                            let sensitive =
                                d.tag.as_deref().is_some_and(|t| sensitive.tag_is_sensitive(t));
                            crate::approvals::wire::ApprovalsLogDetail { detail: d, sensitive }
                        }),
                    },
                    Err(e) => {
                        warn!("approvals log entry failed: {e}");
                        ServerMsg::ApprovalsLogRefused { code: "unavailable".to_string(), request_id: None }
                    }
                };
                let _ = tx.send(reply);
            });
        }

        ClientMsg::ApprovalRevokeSessionRule { tag, rule_id, .. } => {
            let broker = session_mgr.lock().unwrap().approvals().cloned();
            // Same gate as an answer: only the verified Mac app, with the connection's
            // nonce from a process still verified. Anything else changes nothing and is logged.
            let not_allowed = if trust != PeerTrust::OperatorApp {
                Some("not the verified Nostromo app".to_string())
            } else {
                match answer_check {
                    Some(Ok(())) => None,
                    Some(Err(why)) => Some(why),
                    None => Some("ApprovalRevokeSessionRule refused: not checked".to_string()),
                }
            };
            if let Some(why) = not_allowed {
                warn!(conn_key, tag = %log_safe(&tag), ?trust, peer_pid = peer.map(|p| p.pid), "ApprovalRevokeSessionRule refused: {why}");
                let tx = targeted_tx.clone();
                audit_refusal_then(
                    broker,
                    None,
                    AnswerRefusal::NotOperatorApp.as_str(),
                    peer_json(trust, peer),
                    None,
                    Some("revoke_session_rule".to_string()),
                    move || {
                        let _ = tx.send(ServerMsg::Error {
                            message: "not_operator_app: only the Nostromo app can revoke a session rule".to_string(),
                        });
                    },
                );
                return;
            }
            let Some(broker) = broker else { return };
            let (tx, conn, peer) = (
                targeted_tx.clone(),
                conn_key.to_string(),
                peer_json(trust, peer),
            );
            tokio::task::spawn_blocking(move || {
                match broker.revoke_session_rule(&tag, &rule_id, &conn, "app") {
                    crate::approvals::broker::RevokeResult::Revoked => {}
                    // Nothing changed: tell the asker what is true now.
                    crate::approvals::broker::RevokeResult::Unknown => {
                        let _ = tx.send(broker.session_rules_frame(&tag));
                    }
                    crate::approvals::broker::RevokeResult::NotPresenter => {
                        broker.record_refusal(
                            None,
                            AnswerRefusal::NotOperatorApp.as_str(),
                            peer,
                            None,
                            Some("revoke_session_rule"),
                        );
                    }
                }
            });
        }

        // Persisted rules (AP6): the same gate as an answer. Only the verified Mac app with
        // the connection's nonce changes them; anyone else changes nothing and is logged.
        ClientMsg::ApprovalRemoveRule { rule_id, .. } => {
            let Some(broker) = rules_change_gate(
                "remove_rule",
                trust,
                answer_check,
                session_mgr,
                peer,
                conn_key,
                targeted_tx,
            ) else {
                return;
            };
            let (conn, peer) = (conn_key.to_string(), peer_json(trust, peer));
            tokio::task::spawn_blocking(move || {
                let change = broker.remove_persisted_rule(&rule_id, &conn, "app");
                log_rules_change_refusal(&broker, change, peer, "remove_rule");
            });
        }
        ClientMsg::ApprovalRulesKeep { file_sha256, .. } => {
            let Some(broker) = rules_change_gate(
                "keep_rules",
                trust,
                answer_check,
                session_mgr,
                peer,
                conn_key,
                targeted_tx,
            ) else {
                return;
            };
            let (conn, peer) = (conn_key.to_string(), peer_json(trust, peer));
            tokio::task::spawn_blocking(move || {
                let change = broker.keep_quarantined(&file_sha256, &conn, "app");
                log_rules_change_refusal(&broker, change, peer, "keep_rules");
            });
        }
        ClientMsg::ApprovalRulesDiscard { .. } => {
            let Some(broker) = rules_change_gate(
                "discard_rules",
                trust,
                answer_check,
                session_mgr,
                peer,
                conn_key,
                targeted_tx,
            ) else {
                return;
            };
            let (conn, peer) = (conn_key.to_string(), peer_json(trust, peer));
            tokio::task::spawn_blocking(move || {
                let change = broker.discard_quarantined(&conn, "app");
                log_rules_change_refusal(&broker, change, peer, "discard_rules");
            });
        }

        ClientMsg::ClaudeLoginAction {
            action,
            tag,
            hold_id,
            ..
        } => {
            // Only the verified Mac app resends or drops a held message, and only with
            // the connection's nonce from a process still verified (checked by the
            // caller). Anything else changes nothing and is told, with no content.
            let refusal = if trust != PeerTrust::OperatorApp {
                Some("not the verified Nostromo app".to_string())
            } else {
                match answer_check {
                    Some(Ok(())) => None,
                    Some(Err(why)) => Some(why),
                    None => Some("ClaudeLoginAction refused: not checked".to_string()),
                }
            };
            if let Some(why) = refusal {
                debug!(
                    conn_key,
                    ?trust,
                    peer_pid = peer.map(|p| p.pid),
                    "ClaudeLoginAction refused: {why}"
                );
                let _ = targeted_tx.send(ServerMsg::Error {
                    message: NOT_OPERATOR_APP_LOGIN.to_string(),
                });
                return;
            }
            let mut mgr = session_mgr.lock().unwrap();
            match (action, hold_id) {
                (ClaudeLoginActionKind::Retry, Some(hold_id)) => {
                    mgr.resend_held(&tag, &hold_id, ResendTrigger::Manual);
                }
                // Nothing is held to send again; the sender learns where things stand.
                (ClaudeLoginActionKind::Retry, None) => {
                    if let Some(login) = mgr.login() {
                        login.rebroadcast();
                    }
                }
                (ClaudeLoginActionKind::Discard, hold_id) => {
                    mgr.discard_held(&tag, hold_id.as_deref());
                }
            }
        }

        ClientMsg::PaneAction {
            tag,
            pane_id,
            action_id,
            ..
        } => {
            // Same gate as `ClaudeLoginAction`: the verified Mac app, with the
            // connection's nonce from a process still verified (checked by the
            // caller). Anything else changes nothing and is told, with no content.
            let refusal = if trust != PeerTrust::OperatorApp {
                Some("not the verified Nostromo app".to_string())
            } else {
                match answer_check {
                    Some(Ok(())) => None,
                    Some(Err(why)) => Some(why),
                    None => Some("PaneAction refused: not checked".to_string()),
                }
            };
            if let Some(why) = refusal {
                debug!(
                    conn_key,
                    ?trust,
                    peer_pid = peer.map(|p| p.pid),
                    "PaneAction refused: {why}"
                );
                let _ = targeted_tx.send(ServerMsg::Error {
                    message: NOT_OPERATOR_APP_PANE_ACTION.to_string(),
                });
                return;
            }
            let provider = session_mgr.lock().unwrap().pane_content_provider();
            let tx = targeted_tx.clone();
            tokio::spawn(async move {
                let reply = match provider {
                    Some(p) => p.pane_action(&tag, &pane_id, &action_id).await,
                    None => ServerMsg::PaneActionResult {
                        tag,
                        pane_id,
                        action_id,
                        ok: false,
                        message: Some("unknown_action".to_string()),
                        open_url: None,
                    },
                };
                let _ = tx.send(reply);
            });
        }

        ClientMsg::TrackerEdit {
            tag,
            request_id,
            base_version,
            base_epoch,
            ops,
            ..
        } => {
            // A network peer never gets here (`refuse_for_network`). Any other
            // local process is refused too: it could otherwise write as
            // `pane (you)`, get past the agent guard and tick "Ran it". Only the
            // verified Mac app, with the connection's nonce from a process still
            // verified (checked by the caller), edits. Nothing here touches a
            // session: an edit never starts or queues an agent turn.
            let refusal = if trust != PeerTrust::OperatorApp {
                Some("not the verified Nostromo app".to_string())
            } else {
                match answer_check {
                    Some(Ok(())) => None,
                    Some(Err(why)) => Some(why),
                    None => Some("TrackerEdit refused: not checked".to_string()),
                }
            };
            if let Some(why) = refusal {
                debug!(
                    conn_key,
                    ?trust,
                    peer_pid = peer.map(|p| p.pid),
                    "TrackerEdit refused: {why}"
                );
                let _ = targeted_tx.send(ServerMsg::TrackerEditResult {
                    tag,
                    request_id,
                    ok: false,
                    error: Some(TrackerEditError {
                        code: "not_operator_app".to_string(),
                        reason: None,
                        index: None,
                        stale: false,
                    }),
                    version: 0,
                    created: Vec::new(),
                });
                return;
            }
            let provider = session_mgr.lock().unwrap().pane_content_provider();
            let tx = targeted_tx.clone();
            // The daemon's own id of this connection: the pane's writer for
            // the conflict rule. A client can't choose it.
            let client = conn_key.to_string();
            tokio::spawn(async move {
                let reply = match provider {
                    Some(p) => p.tracker_edit(&tag, &request_id, &client, base_version, base_epoch, ops)
                        .await,
                    None => ServerMsg::TrackerEditResult {
                        tag,
                        request_id,
                        ok: false,
                        error: Some(TrackerEditError {
                            code: "not_supported".to_string(),
                            reason: None,
                            index: None,
                            stale: false,
                        }),
                        version: 0,
                        created: Vec::new(),
                    },
                };
                let _ = tx.send(reply);
            });
        }

        ClientMsg::TrackerOpenLink {
            tag,
            item_id,
            link_index,
        } => {
            // A network peer never gets here (`refuse_for_network`). The link
            // is read from the daemon's own board; what opens is a `show`.
            let provider = session_mgr.lock().unwrap().pane_content_provider();
            let tx = targeted_tx.clone();
            tokio::spawn(async move {
                let opened = match provider {
                    Some(p) => p.tracker_open_link(&tag, &item_id, link_index as usize).await,
                    None => Err("not_supported".to_string()),
                };
                if let Err(why) = opened {
                    let _ = tx.send(ServerMsg::Error {
                        message: format!("tracker link not opened: {why}"),
                    });
                }
            });
        }

        ClientMsg::ApprovalRefusalReport {
            request_id,
            control,
            channel,
        } => {
            if trust != PeerTrust::OperatorApp {
                debug!(
                    conn_key,
                    ?trust,
                    "ApprovalRefusalReport dropped: not the verified Nostromo app"
                );
                return;
            }
            let broker = session_mgr.lock().unwrap().approvals().cloned();
            audit_refusal_then(
                broker,
                request_id,
                "synthetic_input_refused",
                peer_json(trust, peer),
                Some(channel),
                Some(control),
                || {},
            );
        }

        ClientMsg::SessionList { .. } => {
            let mgr = session_mgr.lock().unwrap();
            let sessions = mgr.list();
            let _ = targeted_tx.send(ServerMsg::SessionListResp { sessions, host: None });
        }

        ClientMsg::FocusRegistryPush { focuses, schema } => {
            // Only the verified app's schema-2 list is a complete picture with
            // run facts: the one thing the auto-start book is written from.
            let from_app_v2 = trust == PeerTrust::OperatorApp && schema == Some(2);
            let mut focuses = focuses;
            session_mgr
                .lock()
                .unwrap()
                .restore_device_focus_facts(&mut focuses);
            let pushed_for_book = if from_app_v2 { focuses.clone() } else { Vec::new() };
            let (updated, departed, reconcilable, pane_registry) = {
                let mut mgr = session_mgr.lock().unwrap();
                // Defence in depth: `refuse_for_network` already turns a network
                // peer's push away before it gets here. Both of these act on what a
                // push says, so neither may ever run for a network peer: a model a
                // peer names would be an upgrade nobody approved.
                if !trust.is_network() {
                    mgr.mark_teri_fred_focuses(&focuses);
                    mgr.apply_initial_models(&focuses);
                }
                let (updated, departed) = mgr.set_focus_registry(focuses);
                (
                    updated,
                    departed,
                    mgr.reconcilable_focus_tags(),
                    mgr.pane_registry(),
                )
            };

            // The auto-start book: the verified app's list is kept, and a focus
            // gone for two pushes running leaves it (whoever pushed).
            let autostart = session_mgr.lock().unwrap().autostart();
            if let Some(autostart) = autostart {
                autostart.on_registry_push(from_app_v2, &pushed_for_book, &departed);
            }

            // W7 — D8: a focus that is gone takes its per-focus state with it.
            // This is the daemon's only signal that a focus was removed — the
            // Mac detaches rather than stopping the session, so nothing else
            // ever says so. `set_focus_registry` has already applied the
            // reconnect and daemon-created guards, so anything here is a
            // genuine departure.
            //
            // The pin is deleted outright rather than tombstoned, because
            // `nostromo.create_focus` derives its tag deterministically from
            // `(agent, title)` — close and recreate the same focus and the tag
            // comes back. Anything less than deletion would hand the new focus
            // the dead one's PR, which is the PRD's "a removed focus's pin
            // never resurfaces" criterion failing.
            for tag in &departed {
                match crate::data::perri_current_pr::remove_pin(perri_state_dir, tag) {
                    Ok(true) => {
                        tracing::info!(tag = %tag, "focus removed — discarded its PR pin")
                    }
                    Ok(false) => {}
                    Err(e) => {
                        tracing::warn!(tag = %tag, "focus removed but its PR pin could not be discarded: {e}")
                    }
                }
                // Only the verified app may end a focus's terminals (closing
                // one is an operator act). Any other local peer's push still
                // updates the registry, but cannot take a terminal or its pane
                // with it: that focus keeps its layout, and the attempt is
                // audited. The manager locks the pane registry itself, so none
                // of this may run under the registry's lock.
                //
                // The manager's lock is held through the pane removal, so a
                // terminal opened in the focus meanwhile cannot slip between
                // the two (manager first, registry second: the usual order).
                let mut mgr = lock_terminals(terminals);
                // Whoever pushed it, a removed focus follows nothing.
                let follow = mgr.follow();
                if cap.is_some() {
                    mgr.close_focus(tag);
                } else if mgr.has_terminals(tag) {
                    mgr.audit_refused(
                        TerminalRefusalChannel::Ipc,
                        "close",
                        Some(terminal::forbidden_code("close")),
                        None,
                        peer.map(|p| p.pid),
                        peer.map(|p| p.exe.display().to_string()),
                    );
                    drop(mgr);
                    if let Some(follow) = follow {
                        follow.session_ended(tag);
                    }
                    continue;
                }
                if let Some(reg) = &pane_registry {
                    if reg.lock().unwrap().remove_focus(tag) {
                        tracing::info!(tag = %tag, "focus removed — discarded its pane tree and bindings");
                    }
                }
                drop(mgr);
                // A removed focus follows nothing (not under the manager's lock:
                // the follow manager takes it to broadcast).
                if let Some(follow) = follow {
                    follow.session_ended(tag);
                }
            }

            // W7 — D8 backstop. The loop above is the primary mechanism, and it
            // only ever sees removals this daemon was running to witness. A
            // focus removed while the daemon was down, or whose push was never
            // delivered, leaves a pin on disk that no departure will ever name
            // — and `nostromo.create_focus`'s deterministic tag means the next
            // focus of the same name would be handed it.
            //
            // `reconcilable_focus_tags` is `None` until this daemon can vouch
            // for a complete picture (see its doc comment), which is what keeps
            // this from weakening D8a: it can never collect a pin the loop
            // above would have spared.
            if let Some(live) = reconcilable {
                let sweep = crate::data::perri_current_pr::retain_pins(perri_state_dir, &live);
                if !sweep.dropped.is_empty() {
                    tracing::info!(
                        tags = ?sweep.dropped,
                        "discarded PR pins for focuses that no longer exist"
                    );
                }
                // A backstop that tried and failed must not look like one that
                // had nothing to do: the pins it could not remove are exactly
                // the zombies it exists to stop, still on disk and still
                // waiting for `create_focus` to hand them to a reused tag.
                if !sweep.errors.is_empty() {
                    tracing::warn!(
                        errors = ?sweep.errors,
                        "PR pins for departed focuses could not be discarded"
                    );
                }
            }

            // A review focus (Perri) opens with the review queue as its first
            // tab; an old queue-beside-detail layout is migrated to match. This
            // is the moment the Mac app has just told us which focuses exist, so
            // it covers launch. Clients are told the new tree like any layout
            // change.
            if let Some(reg) = &pane_registry {
                let mut reg = reg.lock().unwrap();
                for focus in &updated {
                    let seeded = reg
                        .ensure_review_layout(&focus.tag)
                        .or_else(|| reg.ensure_mother_layout(&focus.tag))
                        .or_else(|| reg.ensure_teri_layout(&focus.tag))
                        .or_else(|| reg.ensure_fred_layout(&focus.tag));
                    if let Some(tree) = seeded {
                        let _ = broadcast_tx.send(ServerMsg::FocusLayout {
                            tag: focus.tag.clone(),
                            tree,
                            focused_pane: None,
                        });
                    }
                }
            }

            // Fan out to every connected, Focuses-subscribed client (incl. this one).
            let _ = broadcast_tx.send(ServerMsg::FocusRegistryUpdated { focuses: updated, host: None });
        }

        ClientMsg::FocusList { .. } => {
            let focuses = {
                let mgr = session_mgr.lock().unwrap();
                mgr.focus_registry()
            };
            let _ = targeted_tx.send(ServerMsg::FocusListResp { focuses, host: None });
        }

        ClientMsg::MotherAction { job_id, action } => {
            let btx = broadcast_tx.clone();
            let conn = conn_key.to_string();
            let origins = session_mgr.lock().unwrap().origin_book();
            tokio::spawn(async move {
                let res = match action {
                    MotherActionKind::Cancel => crate::mother::cancel(&job_id).await,
                    MotherActionKind::Retry => crate::mother::retry(&job_id).await,
                    MotherActionKind::ForceStart => crate::mother::force_start(&job_id).await,
                    MotherActionKind::Archive => crate::mother::archive(&job_id).await,
                };
                if let Err(e) = res {
                    tracing::warn!(conn, %job_id, ?action, "MotherAction failed: {e:#}");
                }
                match crate::mother::list_jobs().await {
                    Ok(mut jobs) => {
                        // Every job in the feed carries who queued it.
                        if let Some(book) = &origins {
                            book.annotate(&mut jobs);
                        }
                        let _ = btx.send(ServerMsg::MotherJobs { jobs, host: None });
                    }
                    Err(e) => tracing::warn!("MotherAction re-poll failed: {e:#}"),
                }
            });
        }

        ClientMsg::MotherResume { job_id, answer } => {
            // A structured hold is the operator's choice, made in Nostromo's Mother panel (the verified
            // app). Anything else on this machine is turned away, without a call to the `mother` CLI.
            // A job with no open decision resumes as before. (TCP peers never reach here: refused above.)
            if trust != PeerTrust::OperatorApp && held_mother_jobs.lock().unwrap().contains(&job_id)
            {
                warn!(
                    conn_key,
                    ?trust,
                    "MotherResume refused: the job has an open decision"
                );
                let _ = targeted_tx.send(ServerMsg::Error {
                    message: MOTHER_HOLD_NEEDS_OPERATOR.to_owned(),
                });
                return;
            }
            let btx = broadcast_tx.clone();
            let conn = conn_key.to_string();
            let origins = session_mgr.lock().unwrap().origin_book();
            tokio::spawn(async move {
                if let Err(e) = crate::mother::resume(&job_id, &answer).await {
                    tracing::warn!(conn, %job_id, "MotherResume failed: {e:#}");
                }
                match crate::mother::list_jobs().await {
                    Ok(mut jobs) => {
                        if let Some(book) = &origins {
                            book.annotate(&mut jobs);
                        }
                        let _ = btx.send(ServerMsg::MotherJobs { jobs, host: None });
                    }
                    Err(e) => tracing::warn!("MotherResume re-poll failed: {e:#}"),
                }
            });
        }

        ClientMsg::PerriAction {
            action,
            pr_number,
            repo,
            tag,
        } => {
            // A disabled Perri must not run `gh` or write its state files.
            // The refusal names no action, repo or PR.
            if !session_mgr
                .lock()
                .unwrap()
                .enabled_agents()
                .is_enabled(crate::agents::Agent::Perri)
            {
                warn!(conn_key, "PerriAction refused: perri is disabled");
                let _ = targeted_tx.send(ServerMsg::Error {
                    message: PERRI_DISABLED.to_owned(),
                });
                return;
            }
            let conn = conn_key.to_string();
            let psd = perri_state_dir.to_path_buf();
            // W7: the PR under review belongs to a focus. A client that names
            // one drives that focus; one that doesn't (a pre-W7 build) drives
            // the built-in `perri` focus, which is where its single PR surface
            // was.
            let tag =
                tag.unwrap_or_else(|| crate::data::perri_current_pr::BUILTIN_PERRI_TAG.to_owned());
            tokio::spawn(async move {
                if let Err(e) = crate::perri_cli::run_perri_action(
                    &action,
                    pr_number,
                    repo.as_deref(),
                    &tag,
                    &psd,
                )
                .await
                {
                    tracing::warn!(conn, %action, "PerriAction failed: {e:#}");
                }
                // The native Perri sources watch dirty-file sentinels; all
                // three actions write their own sentinels in-process now.
                // "load_pr"/"clear" write through `perri_current_pr`
                // (current-pr.dirty, and "clear" also touches queue.dirty).
                // "approve" writes approvals.jsonl + queue.dirty directly.
                // Either way the broadcaster fires without a separate re-poll.
            });
        }

        ClientMsg::DecisionAnswer {
            request_id,
            choice_id,
            ..
        } => {
            // Only the verified Mac app answers for the human: an agent's own
            // script on this socket must not answer the agent's decision. The
            // request stays pending, untouched.
            if trust != PeerTrust::OperatorApp {
                warn!(
                    conn_key,
                    %request_id,
                    ?trust,
                    peer_pid = peer.map(|p| p.pid),
                    peer_exe = ?peer.map(|p| &p.exe),
                    "DecisionAnswer refused: not the verified Nostromo app"
                );
                let _ = targeted_tx.send(ServerMsg::Error {
                    message: NOT_OPERATOR_APP.to_string(),
                });
                return;
            }
            // The operator app, but this frame must also carry the
            // connection's nonce and come from the process verified at Hello
            // (`check_operator_answer`). Refused before the registry is
            // touched, so a refusal changes nothing.
            let refusal = match answer_check {
                Some(Ok(())) => None,
                Some(Err(why)) => Some(why),
                None => Some("DecisionAnswer refused: not checked".to_string()),
            };
            if let Some(why) = refusal {
                warn!(conn_key, %request_id, peer_pid = peer.map(|p| p.pid), "{why}");
                // A refusal never resolves the decision: the asking agent keeps
                // waiting until its own timeout (`timeout_secs`, default 300).
                // Say so once per decision, so the log explains the stall.
                if decisions.lock().unwrap().first_refusal(&request_id) {
                    warn!(
                        conn_key,
                        %request_id,
                        "decision stays pending (the agent waits until its timeout) because its answer was \
                         refused: {why}. Run make mac-install and relaunch the app, then ask again"
                    );
                }
                let _ = targeted_tx.send(ServerMsg::Error {
                    message: NOT_OPERATOR_APP.to_string(),
                });
                return;
            }
            let outcome = decisions.lock().unwrap().answer(&request_id, choice_id);
            match outcome {
                AnswerOutcome::Answered { promoted } => {
                    if let Some(msg) = promoted {
                        let _ = broadcast_tx.send(*msg);
                    }
                }
                AnswerOutcome::AlreadyAnswered => {
                    warn!(conn_key, %request_id, "DecisionAnswer for an already-answered request");
                }
                AnswerOutcome::UnknownRequest => {
                    warn!(conn_key, %request_id, "DecisionAnswer for an unknown request_id");
                }
                AnswerOutcome::UnknownChoice => {
                    warn!(conn_key, %request_id, "DecisionAnswer named a choice the request did not offer");
                    let _ = targeted_tx.send(ServerMsg::Error {
                        message: "decision_answer: choice_id is not one of the offered choices"
                            .to_string(),
                    });
                }
            }
        }

        ClientMsg::ActivitySnapshotRequest { tag, .. } => {
            let streams = {
                let mgr = session_mgr.lock().unwrap();
                activity_streams_wire(&mgr, &tag)
            };
            let _ = targeted_tx.send(ServerMsg::ActivitySnapshot { tag, streams });
        }

        ClientMsg::RenderedShape {
            tag,
            window_id,
            pane_ids,
            rendered_at,
        } => {
            let mgr = session_mgr.lock().unwrap();
            if let Some(reg) = mgr.pane_registry() {
                reg.lock().unwrap().record_rendered_shape(
                    conn_key,
                    &window_id,
                    &tag,
                    pane_ids,
                    rendered_at,
                );
            }
        }

        // A renderer's report of the described-interface version it drew: the
        // verified Mac app's, by window id; any other local process is ignored.
        // No reply. (A paired device's is taken by its pre-dispatch hook.)
        ClientMsg::DescribedInterfaceDrawn {
            tag,
            pane_id,
            window_id,
            version,
            errors,
        } => {
            let registry = session_mgr.lock().unwrap().pane_registry();
            let _ = crate::ipc::drawn_reports::from_local(
                trust,
                conn_key,
                &crate::ipc::drawn_reports::Drawn {
                    tag: &tag,
                    pane_id: &pane_id,
                    window_id: &window_id,
                    version,
                    errors,
                },
                sensitive,
                registry.as_ref(),
                std::time::Instant::now(),
            );
        }

        // Client diagnostics: taken by the pre-dispatch hook (it needs the
        // device hub). A peer that gets here was refused above or answered there.
        ClientMsg::ClientDiagnosticsReport { .. } | ClientMsg::ClientDiagnosticsGet { .. } => {}

        // ── Teri/Fred work views (local peers only; network refused above) ───
        ClientMsg::WorkDetailRequest {
            request_id,
            item_id,
        } => {
            let tx = targeted_tx.clone();
            tokio::spawn(async move {
                let result = if item_id.starts_with("mail:") || item_id.starts_with("event:") {
                    fred_detail_service().detail(&item_id).await
                } else {
                    work_service().detail(&item_id).await
                };
                let _ = tx.send(ServerMsg::WorkDetail {
                    request_id,
                    result: result.into(),
                });
            });
        }

        ClientMsg::StandupDayRequest { request_id, date } => {
            let tx = targeted_tx.clone();
            tokio::spawn(async move {
                let result = match crate::data::standup::standup_service() {
                    Some(source) => source.day(&date).await,
                    None => Err(WorkError::not_available()),
                };
                let _ = tx.send(ServerMsg::StandupDay {
                    request_id,
                    result: result.into(),
                });
            });
        }

        // Slack's verbs: the operator app's alone (checked inside, so the one
        // gate is the one place); a network peer was refused above.
        ClientMsg::SlackConversationRequest { .. }
        | ClientMsg::SlackMarkRead { .. }
        | ClientMsg::SlackSignIn { .. }
        | ClientMsg::SlackSignOut { .. } => {
            crate::ipc::slack_verbs::handle(msg, trust, answer_check, targeted_tx.clone());
        }

        // Archive and undo: gated and audited inside the handler.
        ClientMsg::FredArchive { .. } | ClientMsg::FredUndoArchive { .. } => {
            if let Some(request) = fred_archive_request(&msg) {
                fred_archive_verbs::handle(request, trust, answer_check, targeted_tx.clone());
            }
        }

        // Turning archive permission on or off: the operator app's alone. No
        // success reply; the new state reaches every window in `FredState`.
        ClientMsg::FredArchiveConsent { action, .. } => {
            let refuse = |message: &str| {
                let _ = targeted_tx.send(ServerMsg::Error {
                    message: message.to_owned(),
                });
            };
            if trust != PeerTrust::OperatorApp || !matches!(answer_check, Some(Ok(()))) {
                refuse("only the Nostromo app can change archive permission");
                return;
            }
            let Some(service) = fred_write_consent_service() else {
                refuse("archive permission is not available on this daemon");
                return;
            };
            tokio::spawn(async move {
                match action {
                    FredArchiveConsentAction::Enable => service.enable().await,
                    FredArchiveConsentAction::TurnOff => service.turn_off(),
                }
            });
        }

        ClientMsg::WorkRefresh {
            source,
            fred,
            fred_source,
            fred_reason,
        } => {
            // A named Fred source (Retry on one source, or Fred being opened)
            // asks that source alone, and nothing else is refreshed.
            if let Some(kind) = fred_source {
                crate::data::fred_refresh::request_source(
                    kind,
                    fred_reason.unwrap_or(crate::data::fred_refresh::FredRefreshReason::Retry),
                    std::time::Instant::now(),
                );
                return;
            }
            // `fred`: also wake Fred's mail and calendar sources now (the Mac's
            // Retry on a stale Fred pane).
            if fred {
                crate::data::fred_refresh::request();
            }
            tokio::spawn(async move {
                if let Err(e) = work_service().refresh(source, fred).await {
                    debug!(code = %e.code, "WorkRefresh not performed");
                }
            });
        }

        ClientMsg::PicksRefresh { reason } => {
            tokio::spawn(async move {
                if let Err(e) = work_service().refresh_picks(&reason).await {
                    debug!(code = %e.code, "PicksRefresh not performed");
                }
            });
        }

        ClientMsg::WorkSendPreviewRequest {
            request_id,
            item_id,
        } => {
            let tx = targeted_tx.clone();
            tokio::spawn(async move {
                let result = work_service().send_preview(&item_id).await;
                let _ = tx.send(ServerMsg::WorkSendPreview {
                    request_id,
                    result: result.into(),
                });
            });
        }

        ClientMsg::WorkSend {
            request_id,
            item_id,
            destination,
            agent,
            working_directory,
            label,
            instruction,
            allow_duplicate,
        } => {
            let tx = targeted_tx.clone();
            let request = SendRequest {
                request_id: request_id.clone(),
                item_id,
                destination,
                agent,
                working_directory,
                label,
                instruction,
                allow_duplicate,
                client_id: Some(client_id.to_owned()),
            };
            let sensitive = sensitive.clone();
            tokio::spawn(async move {
                // Inside the scope, the session manager registers every tag
                // the send spawns, seeds or announces *before* doing so, so
                // nothing it creates can reach a network peer before this
                // returns.
                let result = within_work_send(work_service().send(request)).await;
                // The send's outcome names what it created; registering it here
                // as well covers a service that did not go through the session
                // manager, and the Mother job (whose id is not known sooner). Until
                // then the job is withheld from a network peer by its
                // `teri-send` label (`MotherJob::is_work_send`).
                if let Ok(outcome) = &result {
                    if let Some(tag) = &outcome.focus_tag {
                        sensitive.mark_tag_for(
                            tag,
                            MarkReason::new(MarkCode::WorkItem, chrono::Utc::now()),
                        );
                    }
                    if let Some(job_id) = &outcome.job_id {
                        sensitive.mark_job(job_id);
                    }
                }
                let _ = tx.send(ServerMsg::WorkSendResult {
                    request_id,
                    result: result.into(),
                });
            });
        }

        ClientMsg::FredSeed { request_id, text } => {
            let result = seed_fred(session_mgr, &text);
            let _ = targeted_tx.send(ServerMsg::WorkSendResult { request_id, result });
        }

        // ── model switching (mutations: local peers only; refused above) ───
        ClientMsg::ModelCatalogRequest {} => {
            let msg = session_mgr.lock().unwrap().model_hub().catalog_msg();
            let _ = targeted_tx.send(msg);
        }

        ClientMsg::ModelCatalogRefresh {} => {
            let hub = session_mgr.lock().unwrap().model_hub();
            tokio::spawn(async move {
                // The result (or the stale flag) is broadcast by the hub.
                let _ = crate::model::hub::refresh_catalog(&hub).await;
            });
        }

        ClientMsg::SessionModelGet { tag, .. } => {
            let state = session_mgr.lock().unwrap().session_model_state(&tag);
            let _ = targeted_tx.send(ServerMsg::SessionModelState(state));
        }

        ClientMsg::SessionModelSet {
            tag,
            model,
            effort,
            set_as_agent_default,
            request_id,
            actor,
        } => {
            // Only a local peer gets here; it is the user unless it says it is
            // the app-control script.
            let request = SwitchRequest {
                model,
                effort,
                actor: crate::model::Actor::from_wire(actor.as_deref()),
                set_as_agent_default,
                request_id: Some(request_id.clone()),
            };
            let ticket = session_mgr.lock().unwrap().request_switch(&tag, request);
            let tx = targeted_tx.clone();
            tokio::spawn(async move {
                let outcome = ticket.outcome().await;
                let _ = tx.send(model_request_result(request_id, outcome));
            });
        }

        // ── Mother notice switches (the verified app only; network refused above)
        ClientMsg::MotherNoticeSettingsSet { .. } if trust != PeerTrust::OperatorApp => {
            warn!(
                conn_key,
                ?trust,
                "MotherNoticeSettingsSet refused: not the verified Nostromo app"
            );
            let engine = session_mgr.lock().unwrap().notice_engine();
            if let Some(engine) = engine {
                engine.audit_settings_refused("local_other");
            }
            let _ = targeted_tx.send(ServerMsg::Error {
                message: NOT_OPERATOR_APP_NOTICES.to_string(),
            });
        }

        // ── Keep-awake switch (the verified app only; network refused above) ──
        ClientMsg::KeepAwakeGet { .. } | ClientMsg::KeepAwakeSet { .. }
            if trust != PeerTrust::OperatorApp =>
        {
            warn!(
                conn_key,
                ?trust,
                "keep-awake verb refused: not the verified Nostromo app"
            );
            let _ = targeted_tx.send(ServerMsg::Error {
                message: NOT_OPERATOR_APP_KEEP_AWAKE.to_string(),
            });
        }

        ClientMsg::KeepAwakeGet {} => {
            let handle = session_mgr.lock().unwrap().keep_awake();
            match handle {
                Some(h) => {
                    let _ = targeted_tx.send(ServerMsg::KeepAwakeState { state: h.state() });
                }
                None => {
                    let _ = targeted_tx.send(ServerMsg::Error {
                        message: "keep_awake_unavailable".to_string(),
                    });
                }
            }
        }

        ClientMsg::KeepAwakeSet { enabled } => {
            let handle = session_mgr.lock().unwrap().keep_awake();
            match handle {
                None => {
                    let _ = targeted_tx.send(ServerMsg::Error {
                        message: "keep_awake_unavailable".to_string(),
                    });
                }
                Some(h) => {
                    // The file first: it is the one source of truth. Nothing is
                    // applied when it cannot be written.
                    let saved =
                        crate::config::edit::set_keep_awake_enabled(h.config_path(), enabled);
                    match saved {
                        Ok(()) => {
                            if let Err(code) = h.set_enabled(enabled) {
                                let _ = targeted_tx.send(ServerMsg::Error {
                                    message: code.to_string(),
                                });
                            }
                        }
                        Err(e) => {
                            warn!("keep-awake switch not saved: {e:#}");
                            let _ = targeted_tx.send(ServerMsg::Error {
                                message: "keep_awake_save_failed".to_string(),
                            });
                        }
                    }
                    // The state as it is now (the broadcast follows on a change).
                    let _ = targeted_tx.send(ServerMsg::KeepAwakeState { state: h.state() });
                }
            }
        }

        ClientMsg::MotherNoticeSettingsSet {
            scope,
            tag,
            mode,
            enabled,
        } => {
            // Taken out of the manager's lock first: applying a switch may take
            // back a queued notice, which takes the manager's lock.
            let engine = session_mgr.lock().unwrap().notice_engine();
            let outcome = match engine {
                Some(engine) => engine
                    .apply_settings(scope, tag.as_deref(), mode, enabled)
                    .map_err(|e| e.code()),
                None => Err("mother_notices_unavailable"),
            };
            if let Err(code) = outcome {
                let _ = targeted_tx.send(ServerMsg::Error {
                    message: code.to_string(),
                });
            }
        }

        // ── conversation history (the verified app only; network refused above)
        ClientMsg::ConversationHistoryGet { .. }
        | ClientMsg::ConversationResume { .. }
        | ClientMsg::ConversationResumeRelease { .. }
        | ClientMsg::ConversationHistoryRemove { .. }
        | ClientMsg::ConversationHistoryRename { .. }
        | ClientMsg::ConversationHistoryRestore { .. }
        | ClientMsg::ConversationHistoryPurgeRemoved { .. }
        | ClientMsg::ConversationHistorySettingsSet { .. }
            if trust != PeerTrust::OperatorApp =>
        {
            // Agents are local processes and must never read the history.
            warn!(
                conn_key,
                ?trust,
                "a conversation history request was refused: not the verified Nostromo app"
            );
            let _ = targeted_tx.send(ServerMsg::Error {
                message: NOT_OPERATOR_APP_CONVERSATIONS.to_string(),
            });
        }

        ClientMsg::ConversationHistoryGet { request_id } => {
            let reply = session_mgr
                .lock()
                .unwrap()
                .conversation_history_msg(request_id);
            let _ = targeted_tx.send(reply);
        }

        ClientMsg::ConversationResume {
            request_id,
            id,
            new_tag,
            place,
            no_codebase_folder,
            confirm_active_elsewhere,
            agent,
        } => {
            let mut reply = session_mgr.lock().unwrap().resume_conversation_with(
                &id,
                &new_tag,
                crate::ipc::session_manager::ResumeOptions {
                    place: place.as_deref(),
                    no_codebase_folder: no_codebase_folder.as_deref(),
                    confirm_active_elsewhere,
                    agent: agent.as_deref(),
                },
            );
            if let ServerMsg::ConversationResumeResult { request_id: r, .. } = &mut reply {
                *r = request_id;
            }
            let _ = targeted_tx.send(reply);
        }

        ClientMsg::ConversationResumeRelease { tag } => {
            session_mgr.lock().unwrap().release_resumed_tag(&tag);
        }

        ClientMsg::ConversationHistoryRemove { id, .. } => {
            let history = session_mgr.lock().unwrap().conversations();
            history.remove(&id, crate::conversations::now_ms());
        }

        ClientMsg::ConversationHistoryRename { id, title, .. } => {
            let history = session_mgr.lock().unwrap().conversations();
            history.rename(
                &id,
                crate::conversations::normalized_title(title.as_deref()),
                crate::conversations::now_ms(),
            );
        }

        ClientMsg::ConversationHistoryRestore { id, .. } => {
            let history = session_mgr.lock().unwrap().conversations();
            history.restore(&id, crate::conversations::now_ms());
        }

        ClientMsg::ConversationHistoryPurgeRemoved { .. } => {
            let history = session_mgr.lock().unwrap().conversations();
            history.purge_removed(crate::conversations::now_ms());
        }

        ClientMsg::ConversationHistorySettingsSet {
            first_prompts_enabled,
            include_outside,
            ..
        } => {
            let mut mgr = session_mgr.lock().unwrap();
            if let Some(enabled) = first_prompts_enabled {
                mgr.conversations()
                    .set_first_prompts_enabled(enabled, crate::conversations::now_ms());
                if !enabled {
                    mgr.withhold_outside_first_prompts();
                }
            }
            if let Some(on) = include_outside {
                mgr.set_include_outside(on);
            }
        }

        // ── The author's PR list: who is looking, and a reconcile (the verified
        // app only; a network peer was refused above).
        ClientMsg::AuthoredPrsDemand { .. } | ClientMsg::AuthoredPrsRefresh {}
            if trust != PeerTrust::OperatorApp =>
        {
            debug!(conn_key, ?trust, "authored-prs verb ignored: not the verified app");
        }

        // ── The hand-off: tell a focus about a PR, start one, link one. The
        // verified app only; anyone else is told no and it is logged by code.
        msg @ (ClientMsg::AuthoredPrPreviewRequest { .. }
        | ClientMsg::AuthoredPrNotify { .. }
        | ClientMsg::AuthoredPrStartSession { .. }
        | ClientMsg::AuthoredPrLink { .. }
        | ClientMsg::AuthoredPrMarkHandled { .. }
        | ClientMsg::AuthoredPrMerge { .. })
            if trust != PeerTrust::OperatorApp =>
        {
            // The merge verb answers `not_permitted`; the others `not_operator_app`.
            let code = if matches!(msg, ClientMsg::AuthoredPrMerge { .. }) {
                "not_permitted"
            } else {
                "not_operator_app"
            };
            log_authored_pr_refusal(&msg, code);
            let _ = targeted_tx.send(authored_pr_refusal_reply(&msg, code));
        }

        // ── The Perri queue's manual states: the verified app only. Anyone
        // else is told `not_permitted`; it is logged by code alone.
        msg @ (ClientMsg::PerriQueueAct { .. } | ClientMsg::PerriQueueHistory { .. })
            if !crate::ipc::peer::perri_queue_verb_allowed(trust) =>
        {
            warn!(code = "not_permitted", "perri queue verb refused");
            let _ = targeted_tx.send(perri_queue_refusal(&msg, "not_permitted"));
        }

        // A satellite's forwarded write is answered where the uplink's record
        // is known (the connection loop); from any other peer, here, it is
        // refused.
        msg @ (ClientMsg::PerriHiddenWrite { .. } | ClientMsg::PerriHiddenHistory { .. }) => {
            warn!(code = "not_permitted", "perri hidden verb refused");
            let _ = targeted_tx.send(hidden_refusal(&msg, "not_permitted"));
        }

        ClientMsg::PerriQueueAct {
            request_id,
            op,
            repo,
            number,
            reason,
            deferred_to,
            until,
            resurface_on_new_head,
            until_head_changes,
        } => {
            let handle = session_mgr.lock().unwrap().perri_queue_handle();
            let tx = targeted_tx.clone();
            let op = perri_queue_op(
                op,
                repo,
                number,
                reason,
                deferred_to,
                until,
                resurface_on_new_head,
                until_head_changes,
            );
            tokio::spawn(async move {
                use crate::data::perri_curation::{handle::QueueOpError, SetBy};
                let result = match (handle, op) {
                    (_, Err(e)) => Err(e),
                    (None, Ok(_)) => Err(QueueOpError::PerriOff),
                    (Some(h), Ok(op)) => {
                        let actor = SetBy::operator(h.operator_label());
                        h.apply(op, actor).await
                    }
                };
                let reply = perri_queue_act_result(request_id, result);
                if let ServerMsg::PerriQueueActResult { outcome, .. } = &reply {
                    debug!(outcome = outcome.as_str(), "perri queue act answered");
                }
                let _ = tx.send(reply);
            });
        }

        ClientMsg::PerriQueueHistory {
            request_id,
            repo,
            number,
        } => {
            let handle = session_mgr.lock().unwrap().perri_queue_handle();
            let tx = targeted_tx.clone();
            tokio::spawn(async move {
                use crate::data::perri_curation::handle::QueueOpError;
                let result = match handle {
                    None => Err(QueueOpError::PerriOff),
                    Some(h) => h.history(&repo, number).await,
                };
                let reply = match result {
                    Ok(entries) => ServerMsg::PerriQueueHistoryResp {
                        request_id,
                        entries,
                        outcome: "ok".to_owned(),
                    },
                    Err(e) => ServerMsg::PerriQueueHistoryResp {
                        request_id,
                        entries: Vec::new(),
                        outcome: e.code().to_owned(),
                    },
                };
                let _ = tx.send(reply);
            });
        }

        ClientMsg::AuthoredPrPreviewRequest {
            request_id,
            repo,
            number,
            target,
        } => {
            let actions = session_mgr.lock().unwrap().authored_pr_actions();
            let result = match actions {
                Some(a) => crate::ipc::authored_pr_verbs::preview(
                    &a,
                    session_mgr,
                    &repo,
                    number,
                    &target,
                ),
                None => AuthoredPrResult::err("unavailable"),
            };
            let _ = targeted_tx.send(ServerMsg::AuthoredPrPreview { request_id, result });
        }

        ClientMsg::AuthoredPrNotify {
            request_id,
            repo,
            number,
            tag,
            digest,
        } => {
            let actions = session_mgr.lock().unwrap().authored_pr_actions();
            let result = match actions {
                Some(a) => crate::ipc::authored_pr_verbs::notify(
                    &a,
                    session_mgr,
                    &repo,
                    number,
                    &tag,
                    &digest,
                ),
                None => AuthoredPrResult::err("unavailable"),
            };
            debug!(code = authored_pr_code(&result), "authored-pr notify answered");
            let _ = targeted_tx.send(ServerMsg::AuthoredPrNotifyResult { request_id, result });
        }

        ClientMsg::AuthoredPrStartSession {
            request_id,
            repo,
            number,
            folder,
            agent,
            digest,
        } => {
            let actions = session_mgr.lock().unwrap().authored_pr_actions();
            let host = crate::mcp::tools::create_focus::FocusHost {
                session_mgr: Arc::clone(session_mgr),
                broadcast_tx: broadcast_tx.clone(),
            };
            let tx = targeted_tx.clone();
            let client_id = client_id.to_owned();
            tokio::spawn(async move {
                let result = match actions {
                    Some(a) => {
                        crate::ipc::authored_pr_verbs::start_session(
                            &a,
                            host,
                            &client_id,
                            &request_id,
                            &repo,
                            number,
                            &folder,
                            &agent,
                            &digest,
                        )
                        .await
                    }
                    None => AuthoredPrResult::err("unavailable"),
                };
                debug!(code = authored_pr_code(&result), "authored-pr start answered");
                let _ = tx.send(ServerMsg::AuthoredPrStartSessionResult { request_id, result });
            });
        }

        ClientMsg::AuthoredPrLink {
            request_id,
            repo,
            number,
            tag,
        } => {
            let actions = session_mgr.lock().unwrap().authored_pr_actions();
            let result = match actions {
                Some(a) => crate::ipc::authored_pr_verbs::link(
                    &a,
                    session_mgr,
                    &repo,
                    number,
                    tag.as_deref(),
                ),
                None => AuthoredPrResult::err("unavailable"),
            };
            let _ = targeted_tx.send(ServerMsg::AuthoredPrLinkResult { request_id, result });
        }

        ClientMsg::AuthoredPrMarkHandled {
            request_id,
            repo,
            number,
            seen_new_comments,
            seen_unresolved_threads,
        } => {
            let actions = session_mgr.lock().unwrap().authored_pr_actions();
            let result = match actions {
                Some(a) => crate::ipc::authored_pr_verbs::mark_handled(
                    &a,
                    &repo,
                    number,
                    seen_new_comments,
                    seen_unresolved_threads,
                ),
                None => AuthoredPrResult::err("unavailable"),
            };
            debug!(
                code = authored_pr_code(&result),
                "authored-pr mark-handled answered"
            );
            let _ = targeted_tx.send(ServerMsg::AuthoredPrMarkHandledResult { request_id, result });
        }

        ClientMsg::AuthoredPrMerge {
            request_id,
            repo,
            number,
            expected_head_sha_short,
            expected_via,
        } => {
            let actions = session_mgr.lock().unwrap().authored_pr_actions();
            let tx = targeted_tx.clone();
            let by = format!("operator-app:{client_id}");
            tokio::spawn(async move {
                let result = match actions {
                    Some(a) => {
                        a.merge(
                            &request_id,
                            &repo,
                            number,
                            &expected_head_sha_short,
                            expected_via,
                            &by,
                        )
                        .await
                    }
                    None => AuthoredPrResult::err("unreachable"),
                };
                debug!(code = merge_result_code(&result), "authored-pr merge answered");
                let _ = tx.send(ServerMsg::AuthoredPrMergeResult { request_id, result });
            });
        }

        ClientMsg::AuthoredPrsDemand { level } => {
            let board = session_mgr.lock().unwrap().authored_prs();
            if let Some(board) = board {
                board.set(conn_key, &level);
            }
        }

        // A paired device's is taken by `DeviceHub::dispatch_on`; from anyone
        // else it means nothing.
        ClientMsg::ChangesWatch { .. } => {}
        ClientMsg::AuthoredPrsRefresh {} => {
            let board = session_mgr.lock().unwrap().authored_prs();
            if let Some(board) = board {
                board.refresh();
            }
        }

        ClientMsg::ModelDefaultsRequest {} => {
            let msg = session_mgr.lock().unwrap().model_defaults_msg();
            let _ = targeted_tx.send(msg);
        }

        ClientMsg::ModelDefaultSet {
            agent,
            model,
            effort,
            clear,
            request_id,
        } => {
            let outcome = session_mgr
                .lock()
                .unwrap()
                .set_agent_default(&agent, model, effort, clear);
            let _ = targeted_tx.send(model_request_result(request_id, outcome));
        }

        // ── background tasks (the verified app only; network refused above) ─
        // An agent's own script on this socket must not stop another focus's
        // task or read its output. Refused before the registry, a file or the
        // CLI is touched; the reply carries no task content.
        ClientMsg::SessionTaskStop {
            request_id,
            tag,
            task_id,
        } if trust != PeerTrust::OperatorApp => {
            warn!(
                conn_key,
                ?trust,
                "SessionTaskStop refused: not the verified Nostromo app"
            );
            let _ = targeted_tx.send(ServerMsg::SessionTaskStopResult {
                request_id,
                tag,
                task_id,
                outcome: crate::ipc::protocol::TaskStopOutcome::Refused,
                message: Some(NOT_OPERATOR_APP.to_string()),
            });
        }

        // The MCP panel's verb: the same rule. An agent's script must not
        // reconnect or disable another focus's servers.
        ClientMsg::SessionMcp {
            request_id,
            tag,
            action,
            ..
        } if trust != PeerTrust::OperatorApp => {
            warn!(
                conn_key,
                ?trust,
                "SessionMcp refused: not the verified Nostromo app"
            );
            let _ = targeted_tx.send(ServerMsg::SessionMcpResult {
                request_id,
                tag,
                action,
                outcome: crate::ipc::protocol::McpOutcome::Refused,
                message: Some(NOT_OPERATOR_APP.to_string()),
                servers: None,
            });
        }

        ClientMsg::SessionTaskOutput {
            request_id,
            tag,
            task_id,
            ..
        } if trust != PeerTrust::OperatorApp => {
            warn!(
                conn_key,
                ?trust,
                "SessionTaskOutput refused: not the verified Nostromo app"
            );
            let _ = targeted_tx.send(ServerMsg::SessionTaskOutputResult {
                request_id,
                tag,
                task_id,
                outcome: crate::ipc::protocol::TaskOutputOutcome::Refused,
                text: String::new(),
                start_offset: 0,
                end_offset: 0,
                total_bytes: 0,
                source: None,
                message: Some(NOT_OPERATOR_APP.to_string()),
            });
        }

        ClientMsg::SessionTaskStop {
            request_id,
            tag,
            task_id,
        } => {
            let stop = session_mgr.lock().unwrap().task_stop(&tag, &task_id);
            let audit_tag = audit_focus_tag(&tag, sensitive);
            let tx = targeted_tx.clone();
            tokio::spawn(async move {
                let report = stop.await;
                // The line is written before the client hears the outcome.
                log_task_stop(&report, audit_tag);
                let _ = tx.send(ServerMsg::SessionTaskStopResult {
                    request_id,
                    tag,
                    task_id,
                    outcome: report.outcome,
                    message: report.message,
                });
            });
        }

        // The MCP panel: runs off the manager lock, answers the asking
        // connection only. Reconnects and toggles are logged before the reply.
        ClientMsg::SessionMcp {
            request_id,
            tag,
            action,
            server,
            enabled,
        } => {
            let run = session_mgr
                .lock()
                .unwrap()
                .mcp(&tag, action, server.clone(), enabled);
            let audit_tag = audit_focus_tag(&tag, sensitive);
            let tx = targeted_tx.clone();
            tokio::spawn(async move {
                let reply = run.await;
                if matches!(
                    action,
                    crate::ipc::protocol::McpAction::Reconnect
                        | crate::ipc::protocol::McpAction::Toggle
                ) {
                    info!(
                        focus = %audit_tag,
                        ?action,
                        server = %server.as_deref().map(crate::ipc::session_manager::mcp_panel::log_name).unwrap_or_default(),
                        enabled = ?enabled,
                        outcome = ?reply.outcome,
                        "MCP request"
                    );
                }
                let _ = tx.send(ServerMsg::SessionMcpResult {
                    request_id,
                    tag,
                    action,
                    outcome: reply.outcome,
                    message: reply.message,
                    servers: reply.servers,
                });
            });
        }

        // Pairing and device administration are dispatched by `handle_client`
        // through the device hub before this function runs. What reaches here is
        // either a device-side verb sent on an established connection, or an
        // admin verb with no hub: nothing to do.
        ClientMsg::PairCheck { .. }
        | ClientMsg::Pair { .. }
        | ClientMsg::DeviceUnpairSelf
        | ClientMsg::DeviceRotateToken { .. }
        | ClientMsg::DevicePairStart { .. }
        | ClientMsg::DevicePairCancel { .. }
        | ClientMsg::DeviceList { .. }
        | ClientMsg::DeviceRevoke { .. }
        | ClientMsg::DeviceRename { .. }
        | ClientMsg::DeviceSetAdmin { .. }
        | ClientMsg::DeviceTvRequests { .. }
        | ClientMsg::DeviceTvApprove { .. }
        | ClientMsg::DeviceTvDeny { .. }
        | ClientMsg::DeviceTvSetLevel { .. }
        | ClientMsg::DeviceTvProfile { .. }
        | ClientMsg::DeviceSetTier { .. }
        | ClientMsg::DeviceActConfirm { .. }
        | ClientMsg::DeviceAcceptancesReport { .. } => {
            debug!(?trust, "device verb ignored on this connection");
        }

        // The satellite-local acceptance verbs are answered in `handle_client`
        // (`act_local_reply`); a peer that reaches here was refused above.
        ClientMsg::DeviceActAccept { .. }
        | ClientMsg::DeviceActAcceptancesGet { .. }
        | ClientMsg::FocusDeviceSendSet { .. }
        | ClientMsg::DeviceApprovalsSet { .. }
        | ClientMsg::DeviceApprovalsGet { .. }
        | ClientMsg::DeviceDecisionsSet { .. }
        | ClientMsg::DeviceDecisionsGet { .. }
        | ClientMsg::DevicePerriSet { .. }
        | ClientMsg::DevicePerriGet { .. }
        | ClientMsg::DeviceSessionsSet { .. }
        | ClientMsg::DeviceSessionsGet { .. }
        | ClientMsg::PerriDecisionsGet { .. }
        | ClientMsg::PerriDecisionAnswer { .. }
        | ClientMsg::PerriRunStart { .. }
        | ClientMsg::PerriRunStop { .. }
        | ClientMsg::PerriRunGet { .. }
        | ClientMsg::PerriAutoGet { .. }
        | ClientMsg::PerriAutoSet { .. }
        | ClientMsg::PerriAutoLog { .. }
        | ClientMsg::DeviceSharingGet { .. }
        | ClientMsg::DeviceSharingSet { .. }
        | ClientMsg::SessionSharingSet { .. }
        | ClientMsg::DeviceActivityQuery { .. } => {
            debug!(?trust, "act acceptance verb ignored on this connection");
        }

        // A device's action reaches a satellite only from the primary (an
        // uplink `act` frame, run by `act::executor` without passing here), and
        // a paired phone's is taken by the act hook first. Whatever reaches
        // here (a local process, the operator app, a routed peer) is refused:
        // nothing is written.
        // A paired device's Show is answered in the connection loop before it
        // gets here; whatever reaches here (a local process, the operator app, a
        // routed peer; a TCP peer was refused above) is refused: nothing is
        // routed and no picture is sent. A visual frame is written to a paired
        // device alone, so the refusal is an error.
        ClientMsg::VisualShow { .. } => {
            warn!(?trust, "a visual_show from a peer that is not a paired device was refused");
            let _ = targeted_tx.send(ServerMsg::Error {
                message: VISUAL_SHOW_ONLY_FROM_DEVICE.to_string(),
            });
        }
        ClientMsg::DeviceActSend { .. }
        | ClientMsg::DeviceActStop { .. }
        | ClientMsg::DeviceActAnswer { .. }
        | ClientMsg::DeviceActApprove { .. }
        | ClientMsg::DeviceActDecide { .. }
        | ClientMsg::DeviceActPerriQueue { .. }
        | ClientMsg::DeviceActPerriStart { .. }
        | ClientMsg::DeviceActPerriDecide { .. }
        | ClientMsg::DeviceActPerriAuto { .. }
        | ClientMsg::DevicePerriAutoOff { .. }
        | ClientMsg::PerriReviewRead { .. }
        | ClientMsg::NewSessionOptionsGet { .. }
        | ClientMsg::DeviceActSessionCreate { .. }
        | ClientMsg::DeviceActPairWatch { .. }
        | ClientMsg::DeviceActStatus { .. } => {
            warn!(?trust, "a device action from a local or routed peer was refused");
            let _ = targeted_tx.send(ServerMsg::Error {
                message: DEVICE_ACT_ONLY_FROM_PRIMARY.to_string(),
            });
        }

        // Whether the operator is at the Mac (W13, S7a): from the verified app
        // only; from any other local peer it is ignored. (A network peer was
        // refused above: it is not a network verb.) No reply.
        ClientMsg::OperatorPresence { state } => {
            if trust == PeerTrust::OperatorApp {
                let changed = decisions.lock().unwrap().set_presence(conn_key, state);
                for frame in changed {
                    let _ = broadcast_tx.send(frame);
                }
            } else {
                debug!(?trust, "operator presence ignored: not the verified Nostromo app");
            }
        }

        // The push verbs are a paired phone's, handled by the push engine before
        // this function runs; what reaches here is from a peer it does not serve.
        ClientMsg::RegisterPush { .. }
        | ClientMsg::SetPushPrefs { .. }
        | ClientMsg::PushSentLog
        | ClientMsg::PushWaiting
        | ClientMsg::PushDetail { .. }
        | ClientMsg::PushAdminStatus { .. }
        | ClientMsg::PushAdminTest { .. } => {
            debug!(?trust, "push verb ignored on this connection");
        }

        // The commands a session's CLI reports: a local answer to the asking
        // client, from what the daemon already read. Network refused earlier.
        ClientMsg::SessionCommandsGet { request_id, tag } => {
            let (source, commands) = session_mgr.lock().unwrap().session_commands(&tag);
            let _ = targeted_tx.send(ServerMsg::SessionCommands {
                request_id,
                tag,
                source: source.as_str().to_owned(),
                commands,
            });
        }

        ClientMsg::SessionTaskOutput {
            request_id,
            tag,
            task_id,
            offset,
            max_bytes,
        } => {
            let read = session_mgr
                .lock()
                .unwrap()
                .task_output(&tag, &task_id, offset, max_bytes);
            let tx = targeted_tx.clone();
            tokio::spawn(async move {
                let reply = read.await;
                let _ = tx.send(ServerMsg::SessionTaskOutputResult {
                    request_id,
                    tag,
                    task_id,
                    outcome: reply.outcome,
                    text: reply.text,
                    start_offset: reply.start_offset,
                    end_offset: reply.end_offset,
                    total_bytes: reply.total_bytes,
                    source: reply.source,
                    message: reply.message,
                });
            });
        }

        // These are already handled during handshake; ignore duplicates.
        ClientMsg::Hello { .. } | ClientMsg::Subscribe { .. } => {}
    }
}

/// `tag` as an activity line may name it: a sensitive focus's tag can embed a
/// work item's title, so it is logged as its opaque id.
/// The terminal manager, even if a panic poisoned its lock: a local
/// handshake must not fail because of an earlier panic elsewhere.
fn lock_terminals(
    terminals: &Mutex<TerminalManager>,
) -> std::sync::MutexGuard<'_, TerminalManager> {
    terminals.lock().unwrap_or_else(|e| e.into_inner())
}

/// The environment tunnel verbs (see `crate::env_access::broker`). A network
/// peer never gets here (`refuse_for_network`). The asker's pid comes from the
/// socket, never from the frame.
fn handle_env_access_msg(
    msg: ClientMsg,
    trust: PeerTrust,
    cap: Option<&OperatorCap>,
    peer: Option<&PeerInfo>,
    conn_key: &str,
    terminals: &Arc<Mutex<TerminalManager>>,
    targeted_tx: &mpsc::UnboundedSender<ServerMsg>,
) {
    use crate::env_access::{OpenRequest, TunnelRefusal};
    let tunnels = lock_terminals(terminals).env_access();
    let Some(tunnels) = tunnels else {
        let reply = match msg {
            ClientMsg::EnvTunnelOpen { .. } | ClientMsg::EnvTunnelClose { .. } => {
                ServerMsg::EnvTunnelRefused {
                    code: TunnelRefusal::PolicyAbsent.code().into(),
                }
            }
            ClientMsg::EnvTunnelList => ServerMsg::EnvTunnelList { tunnels: vec![] },
            _ => return,
        };
        let _ = targeted_tx.send(reply);
        return;
    };
    // The verified app's answers, previews and reloads need its cap too.
    let operator = trust == PeerTrust::OperatorApp && cap.is_some();
    match msg {
        ClientMsg::EnvTunnelOpen { tunnel_id } => {
            let req = OpenRequest {
                tunnel_id,
                peer_pid: peer
                    .and_then(|p| u32::try_from(p.pid).ok())
                    .filter(|p| *p > 1),
            };
            let tx = targeted_tx.clone();
            tokio::spawn(async move {
                let gone = {
                    let tx = tx.clone();
                    async move { tx.closed().await }
                };
                let reply = match tunnels.open_until(req, gone).await {
                    Ok(opened) => ServerMsg::EnvTunnelOpened {
                        tunnel_id: opened.tunnel_id.clone(),
                        port: opened.port,
                        expires_at: opened
                            .expires_at
                            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    },
                    Err(refusal) => ServerMsg::EnvTunnelRefused {
                        code: refusal.code().into(),
                    },
                };
                // The asker left while the tunnel opened: nobody holds its port.
                if let (Err(_), ServerMsg::EnvTunnelOpened { tunnel_id, .. }) =
                    (tx.send(reply.clone()), &reply)
                {
                    let _ = tunnels.close(tunnel_id).await;
                }
            });
        }
        ClientMsg::EnvTunnelClose { tunnel_id } => {
            let tx = targeted_tx.clone();
            tokio::spawn(async move {
                let reply = match tunnels.close(&tunnel_id).await {
                    Ok(()) => ServerMsg::EnvTunnelList {
                        tunnels: tunnels.list(),
                    },
                    Err(refusal) => ServerMsg::EnvTunnelRefused {
                        code: refusal.code().into(),
                    },
                };
                let _ = tx.send(reply);
            });
        }
        ClientMsg::EnvTunnelList => {
            let _ = targeted_tx.send(ServerMsg::EnvTunnelList {
                tunnels: tunnels.list(),
            });
        }
        ClientMsg::EnvTunnelConfirmAnswer {
            request_id,
            approve,
        } => {
            if operator && !tunnels.answer(trust, conn_key, &request_id, approve) {
                debug!(
                    conn_key,
                    "env tunnel answer for no pending request: ignored"
                );
            }
        }
        ClientMsg::EnvPolicyReloadPreview if operator => {
            if let Some(reply) = tunnels.preview(trust, conn_key) {
                let _ = targeted_tx.send(reply);
            }
        }
        ClientMsg::EnvPolicyReloadConfirm { preview_id } if operator => {
            let tx = targeted_tx.clone();
            let conn_key = conn_key.to_owned();
            tokio::spawn(async move {
                if let Some(reply) = tunnels.confirm_reload(trust, &conn_key, &preview_id).await {
                    let _ = tx.send(reply);
                }
            });
        }
        // A preview or reload from anyone but the verified app is ignored.
        _ => {}
    }
}

/// A terminal verb from a local peer. Without an [`OperatorCap`] it changes
/// nothing: the peer gets `terminal_refused` and the attempt is audited (a
/// refusal report from a non-operator is only logged). With one, the verb
/// runs; a failure is answered with `terminal_refused` and its code.
fn handle_terminal_msg(
    msg: ClientMsg,
    cap: Option<&OperatorCap>,
    peer: Option<&PeerInfo>,
    conn_key: &str,
    terminals: &Arc<Mutex<TerminalManager>>,
    targeted_tx: &mpsc::UnboundedSender<ServerMsg>,
) {
    let Some(op) = terminal::op_of(&msg) else {
        return;
    };
    let terminal_id = terminal::terminal_id_of(&msg).map(str::to_string);
    let refuse = |code: &str| {
        let _ = targeted_tx.send(ServerMsg::TerminalRefused {
            op: op.to_string(),
            terminal_id: terminal_id.clone(),
            code: code.to_string(),
        });
    };

    let Some(cap) = cap else {
        match msg {
            // Detaching only ever releases this connection's own attachment
            // (and a non-operator has none).
            ClientMsg::TerminalDetach { .. } => {}
            ClientMsg::TerminalRefusalReport { .. } => {
                debug!(
                    conn_key,
                    "terminal_refusal_report from a non-operator peer ignored"
                );
            }
            _ => {
                let code = terminal::forbidden_code(op);
                // Audited before the peer is told no.
                lock_terminals(terminals).audit_refused(
                    TerminalRefusalChannel::Ipc,
                    op,
                    Some(code),
                    terminal_id.as_deref(),
                    peer.map(|p| p.pid),
                    peer.map(|p| p.exe.display().to_string()),
                );
                refuse(code);
            }
        }
        return;
    };

    let mut mgr = lock_terminals(terminals);
    let result = match msg {
        ClientMsg::TerminalOpenLocal {
            tag,
            relative_to,
            position,
            cwd,
            client_request_id,
        } => mgr
            .open_local(
                cap,
                terminal::OpenLocal {
                    tag,
                    relative_to,
                    position,
                    cwd,
                    client_request_id: Some(client_request_id),
                },
            )
            .map(|_| ()),
        ClientMsg::TerminalAttach { terminal_id } => mgr.attach(cap, conn_key, &terminal_id),
        ClientMsg::TerminalDetach { terminal_id } => {
            mgr.detach(conn_key, &terminal_id);
            Ok(())
        }
        ClientMsg::TerminalInput {
            terminal_id,
            bytes,
            auto_reply,
            via,
        } => {
            use base64::Engine as _;
            match base64::engine::general_purpose::STANDARD.decode(bytes.as_bytes()) {
                Ok(bytes) if auto_reply => mgr.auto_reply(cap, &terminal_id, &bytes),
                Ok(bytes) => mgr.input_via(cap, &terminal_id, &bytes, via.as_deref()),
                Err(_) => Err(terminal::TerminalError::InvalidBytes),
            }
        }
        ClientMsg::TerminalResize {
            terminal_id,
            cols,
            rows,
        } => mgr.resize(cap, &terminal_id, cols, rows),
        ClientMsg::TerminalClose { terminal_id } => mgr.close(cap, &terminal_id),
        ClientMsg::TerminalRestart { terminal_id } => mgr.restart(cap, &terminal_id).map(|_| ()),
        ClientMsg::TerminalKeepAlive { terminal_id } => mgr.keep_alive(cap, &terminal_id),
        ClientMsg::TerminalStagingInserted {
            terminal_id,
            entry_id,
            bytes,
            confirmed,
        } => mgr.staging_inserted(cap, &terminal_id, &entry_id, bytes, confirmed),
        ClientMsg::TerminalStagingRemove {
            terminal_id,
            entry_id,
            archive,
        } => mgr.staging_remove(cap, &terminal_id, &entry_id, archive),
        ClientMsg::TerminalStagingClear { terminal_id } => mgr.staging_clear(cap, &terminal_id),
        ClientMsg::TerminalStagingSetEnabled {
            terminal_id,
            enabled,
        } => mgr.staging_set_enabled(cap, &terminal_id, enabled),
        ClientMsg::TerminalStagingSetGlobal { enabled } => {
            mgr.staging_set_global(cap, conn_key, enabled)
        }
        ClientMsg::TerminalStagingUiEvent { terminal_id, event } => {
            mgr.staging_ui_event(cap, &terminal_id, &event)
        }
        ClientMsg::TerminalRefusalReport {
            terminal_id,
            op,
            channel,
        } => {
            let channel = TerminalRefusalChannel::parse(&channel)
                .unwrap_or(TerminalRefusalChannel::AppControl);
            mgr.audit_refused(
                channel,
                &bounded_reason(&op),
                None,
                terminal_id.as_deref(),
                None,
                None,
            );
            Ok(())
        }
        _ => Ok(()),
    };
    drop(mgr);
    if let Err(e) = result {
        refuse(e.code());
    }
}

/// `run_command_start`, `run_command_stop` and `run_command_refusal_report`.
/// Without an [`OperatorCap`] they change nothing: a start is answered
/// `run_command_refused` (to this connection only) and every attempt is audited
/// with the peer's pid and exe; a refusal report from anyone else is ignored.
/// Nothing here is ever written to the broadcast channel: run frames go only to
/// the `run_command_ui` operator connections the terminal manager holds.
fn handle_run_msg(
    msg: ClientMsg,
    cap: Option<&OperatorCap>,
    peer: Option<&PeerInfo>,
    conn_key: &str,
    terminals: &Arc<Mutex<TerminalManager>>,
    targeted_tx: &mpsc::UnboundedSender<ServerMsg>,
) {
    let Some(cap) = cap else {
        let (tag, gesture, request_id) = match &msg {
            ClientMsg::RunCommandStart {
                tag,
                gesture,
                client_request_id,
                ..
            } => (
                Some(tag.clone()),
                Some(*gesture),
                Some(client_request_id.clone()),
            ),
            ClientMsg::RunCommandStop { .. } => (None, None, None),
            _ => {
                debug!(
                    conn_key,
                    "run_command_refusal_report from a non-operator peer ignored"
                );
                return;
            }
        };
        let refusal = terminal::run::RunRefusal::Forbidden;
        // Audited before the peer is told no.
        lock_terminals(terminals).audit_run_refused(
            TerminalRefusalChannel::Ipc,
            tag.as_deref(),
            refusal.code(),
            gesture,
            peer.map(|p| p.pid),
            peer.map(|p| p.exe.display().to_string()),
        );
        if let Some(client_request_id) = request_id {
            let _ = targeted_tx.send(ServerMsg::RunCommandRefused {
                client_request_id,
                code: refusal.code().into(),
                detail: refusal.detail(),
            });
        }
        return;
    };
    match msg {
        ClientMsg::RunCommandStart {
            client_request_id,
            tag,
            script,
            cwd,
            gesture,
            source,
        } => {
            let result = lock_terminals(terminals).run_start(
                cap,
                conn_key,
                terminal::RunRequest {
                    client_request_id: client_request_id.clone(),
                    tag,
                    script,
                    cwd,
                    gesture,
                    source,
                },
            );
            if let Err(refusal) = result {
                let _ = targeted_tx.send(ServerMsg::RunCommandRefused {
                    client_request_id,
                    code: refusal.code().into(),
                    detail: refusal.detail(),
                });
            }
        }
        ClientMsg::RunCommandStop { run_id } => {
            lock_terminals(terminals).run_stop(cap, conn_key, &run_id);
        }
        ClientMsg::CommandOffersSetEnabled { enabled } => {
            lock_terminals(terminals).offers_set_enabled(cap, conn_key, enabled);
        }
        // The `channel` the app names is not used: the app witnesses only its
        // own gate, so the daemon audits it as `app_control` (see
        // `TerminalManager::run_refusal_report`).
        ClientMsg::RunCommandRefusalReport { op, .. } => {
            lock_terminals(terminals).run_refusal_report(cap, &op);
        }
        _ => {}
    }
}

/// `remote_shell_open` and `remote_shell_answer`. Without an [`OperatorCap`]
/// they change nothing: the peer is told `terminal_refused` and the attempt is
/// audited (`op: "control"`), so nothing but the verified app can say Connect.
fn handle_remote_shell_msg(
    msg: ClientMsg,
    cap: Option<&OperatorCap>,
    peer: Option<&PeerInfo>,
    conn_key: &str,
    terminals: &Arc<Mutex<TerminalManager>>,
    targeted_tx: &mpsc::UnboundedSender<ServerMsg>,
) {
    let op = terminal::op_of(&msg).unwrap_or("control");
    let refuse = |code: &str| {
        let _ = targeted_tx.send(ServerMsg::TerminalRefused {
            op: op.to_string(),
            terminal_id: None,
            code: code.to_string(),
        });
    };
    let Some(cap) = cap else {
        let code = terminal::forbidden_code(op);
        // Audited before the peer is told no.
        lock_terminals(terminals).audit_refused(
            TerminalRefusalChannel::Ipc,
            op,
            Some(code),
            None,
            peer.map(|p| p.pid),
            peer.map(|p| p.exe.display().to_string()),
        );
        refuse(code);
        return;
    };
    match msg {
        ClientMsg::RemoteShellAnswer {
            request_id,
            decision,
            invite_follow,
        } => {
            let Some(decision) = terminal::remote_request::Decision::parse(&decision) else {
                refuse("invalid_decision");
                return;
            };
            // A late or unknown answer, or one from a connection that was never
            // shown the sheet, changes nothing.
            let _applied = lock_terminals(terminals).remote_answer(
                cap,
                conn_key,
                &request_id,
                decision,
                invite_follow,
            );
        }
        ClientMsg::RemoteShellOpen {
            tag,
            project,
            environment,
            service,
            shell_type,
        } => {
            // The same flow as an agent's request, on its own task: the sheet
            // can wait for minutes and this connection keeps being served.
            let terminals = Arc::clone(terminals);
            let targeted_tx = targeted_tx.clone();
            tokio::spawn(async move {
                let result = terminal::remote_request::run(
                    &terminals,
                    terminal::remote_request::RemoteRequest {
                        requested_by: crate::ipc::protocol::RemoteRequester {
                            kind: "user".into(),
                            tag: None,
                            agent: None,
                        },
                        tag,
                        project,
                        environment,
                        service,
                        shell_type,
                        reason: None,
                        timeout: terminal::remote_request::DEFAULT_TIMEOUT,
                        placement: terminal::launcher::Placement::default(),
                    },
                )
                .await;
                // A request that ended before any sheet was shown is reported
                // to the asker; the rest is reported by `remote_shell_resolved`.
                use terminal::remote_request::RemoteResult as R;
                let code = match result {
                    R::NotConfigured(_) => Some("remote_shells_not_configured"),
                    R::InvalidTarget(_) => Some("invalid_target"),
                    R::NoOperator => Some("no_operator"),
                    R::RequestPending => Some("request_pending"),
                    R::RequestCooldown => Some("request_cooldown"),
                    R::RequestLimit => Some("request_limit"),
                    R::Connected(_)
                    | R::Superseded
                    | R::Cancelled
                    | R::Dismissed
                    | R::TimedOut
                    | R::ConnectFailed(_) => None,
                };
                if let Some(code) = code {
                    let _ = targeted_tx.send(ServerMsg::TerminalRefused {
                        op: "remote_open".into(),
                        terminal_id: None,
                        code: code.into(),
                    });
                }
            });
        }
        _ => {}
    }
}

/// An operator connection is gone (closed, or its access revoked). When it was
/// the last, every terminal follow ends: nobody is left who can see or stop one.
fn unregister_operator(terminals: &Arc<Mutex<TerminalManager>>, cap: &OperatorCap, conn_key: &str) {
    let follow = {
        let mut mgr = lock_terminals(terminals);
        mgr.unregister_conn(cap, conn_key);
        (!mgr.has_operator_conns()).then(|| mgr.follow()).flatten()
    };
    // Not under the manager's lock: the follow manager takes it to broadcast.
    if let Some(follow) = follow {
        follow.app_closed();
    }
}

/// `terminal_follow_invite`, `terminal_follow_stop`, `terminal_follow_resume`
/// and `terminal_send_selection`. Without an [`OperatorCap`] they change nothing:
/// the peer is told `terminal_refused` and the attempt is audited. An invite
/// also needs a connection that declared `terminal_follow_ui` (one that can
/// show who follows and stop it); a selection does not (it starts nothing).
fn handle_follow_msg(
    msg: ClientMsg,
    cap: Option<&OperatorCap>,
    peer: Option<&PeerInfo>,
    conn_key: &str,
    terminals: &Arc<Mutex<TerminalManager>>,
    targeted_tx: &mpsc::UnboundedSender<ServerMsg>,
) {
    let op = terminal::op_of(&msg).unwrap_or("control");
    let terminal_id = terminal::terminal_id_of(&msg).map(str::to_string);
    let refuse = |code: &str| {
        let _ = targeted_tx.send(ServerMsg::TerminalRefused {
            op: op.to_string(),
            terminal_id: terminal_id.clone(),
            code: code.to_string(),
        });
    };
    // A verified app that lacks a capability is refused and audited like any
    // other refusal here.
    let refuse_ui_required = |code: &str| {
        lock_terminals(terminals).audit_refused(
            TerminalRefusalChannel::Ipc,
            op,
            Some(code),
            terminal_id.as_deref(),
            peer.map(|p| p.pid),
            peer.map(|p| p.exe.display().to_string()),
        );
        refuse(code);
    };
    let Some(cap) = cap else {
        let code = terminal::forbidden_code(op);
        // Audited before the peer is told no.
        lock_terminals(terminals).audit_refused(
            TerminalRefusalChannel::Ipc,
            op,
            Some(code),
            terminal_id.as_deref(),
            peer.map(|p| p.pid),
            peer.map(|p| p.exe.display().to_string()),
        );
        refuse(code);
        return;
    };
    let (follow, can_show, can_show_staging_only) = {
        let mgr = lock_terminals(terminals);
        (
            mgr.follow(),
            mgr.conn_has_capability(conn_key, terminal::TERMINAL_FOLLOW_UI),
            mgr.conn_has_capability(conn_key, terminal::TERMINAL_STAGING_ONLY_UI),
        )
    };
    let Some(follow) = follow else {
        refuse("follow_unavailable");
        return;
    };
    // The terminal manager's lock is not held here: the follow manager takes it.
    let result = match msg {
        ClientMsg::TerminalFollowInvite {
            terminal_id,
            follower_tag,
            include_screen,
        } => {
            if !can_show {
                refuse_ui_required("terminal_follow_ui_required");
                return;
            }
            follow.invite(
                cap,
                &terminal_id,
                &follower_tag,
                include_screen,
                terminal::follow::FollowVia::Control,
            )
        }
        ClientMsg::TerminalFollowInviteStagingOnly {
            terminal_id,
            follower_tag,
        } => {
            if !can_show || !can_show_staging_only {
                refuse_ui_required("terminal_staging_only_ui_required");
                return;
            }
            follow.invite_staging_only(cap, &terminal_id, &follower_tag)
        }
        ClientMsg::TerminalFollowStop { terminal_id } => follow.stop(cap, &terminal_id),
        ClientMsg::TerminalFollowResume { terminal_id } => follow.resume(cap, &terminal_id),
        ClientMsg::TerminalSendSelection {
            terminal_id,
            target_tag,
            text,
        } => follow.send_selection(cap, &terminal_id, &target_tag, &text),
        _ => return,
    };
    if let Err(e) = result {
        refuse(e.code());
    }
}

fn audit_focus_tag(tag: &str, sensitive: &SensitiveTags) -> String {
    if sensitive.tag_is_sensitive(tag) {
        sensitive.opaque_tag(tag)
    } else {
        tag.to_owned()
    }
}

/// Append the audit line for a stop the user asked for: actor, the focus,
/// the task's kind and description, and how it ended.
fn log_task_stop(report: &crate::ipc::session_manager::StopReport, focus_tag: String) {
    use crate::ipc::protocol::TaskStopOutcome as Stop;
    use crate::model::activity::{
        activity_path, append_task, Outcome, TaskActivity, TaskActivityKind,
    };
    let (outcome, reason) = match report.outcome {
        Stop::Accepted => (Outcome::Applied, None),
        Stop::Refused => (
            Outcome::Refused,
            report.message.as_deref().map(bounded_reason),
        ),
        Stop::NotRunning => (Outcome::Refused, Some("not_running".to_owned())),
        Stop::Timeout => (Outcome::Failed, Some("timeout".to_owned())),
        Stop::Unsupported => (Outcome::Failed, Some("unsupported".to_owned())),
    };
    let description = report
        .label
        .as_ref()
        .map(|l| crate::ipc::task_output::truncate_chars(&l.description, 200));
    // The summary is what the activity stream shows: it names the kind of task,
    // never its description (a command line or a prompt).
    let what = report.label.as_ref().map_or("task", |l| l.kind.label());
    let agent = (!report.agent_name.is_empty()).then(|| report.agent_name.clone());
    append_task(
        &activity_path(),
        &TaskActivity {
            agent: agent.clone().unwrap_or_else(|| "claude".to_owned()),
            kind: TaskActivityKind::TaskStop,
            summary: format!("Stop of a {what}: {}.", outcome_word(outcome)),
            session_id: report.session_id.clone(),
            agent_type: agent,
            focus_tag: Some(focus_tag),
            actor: "user".to_owned(),
            task_kind: report.label.as_ref().map(|l| l.kind),
            description,
            outcome,
            reason,
        },
    );
}

/// The CLI's refusal text as an audit `reason`: control characters stripped,
/// at most 120 characters.
fn bounded_reason(text: &str) -> String {
    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
    crate::ipc::task_output::truncate_chars(&clean, 120)
}

fn outcome_word(outcome: crate::model::activity::Outcome) -> &'static str {
    use crate::model::activity::Outcome;
    match outcome {
        Outcome::Applied => "applied",
        Outcome::Failed => "failed",
        Outcome::Denied => "denied",
        Outcome::Expired => "expired",
        Outcome::Refused => "refused",
    }
}

/// Does this client take model frames? Only by naming `Topic::Model`: unlike
/// other topics, the empty "everything" list does not include it, because a
/// client that predates model switching can't decode a transcript carrying a
/// `TurnBlock::Note` (it drops the whole `SessionTurns` frame).
fn wants_model(topics: &[Topic]) -> bool {
    topics.contains(&Topic::Model)
}

/// Does this client take the author's PR list? Only by naming
/// `Topic::AuthoredPrs`: an older client that subscribes to everything must
/// not be sent a frame it does not know.
/// The topics a connection is actually subscribed to: the author's PR list
/// (repos, titles, who owns what) is delivered to the verified Nostromo app
/// only, as its verbs are. Another local client that names it gets nothing. A
/// paired device keeps the name, which is how it asks for
/// `changes_device_state`; the Mac's own `authored_prs` frame is `LocalOnly`
/// and never reaches it.
fn deliverable_topics(mut topics: Vec<Topic>, trust: PeerTrust) -> Vec<Topic> {
    if !matches!(trust, PeerTrust::OperatorApp | PeerTrust::Paired) {
        topics.retain(|t| *t != Topic::AuthoredPrs);
    }
    // The device list is administration: never for a network peer, except a
    // satellite allowed at least `read_only`, which gets nothing else.
    match trust {
        // Never empty (empty means "everything"); `may_receive` drops what the
        // level does not allow.
        PeerTrust::Satellite { .. } => topics = vec![Topic::Devices],
        _ if trust.is_network() => topics.retain(|t| *t != Topic::Devices),
        _ => {}
    }
    topics
}

/// The answer to `DeviceActAccept` / `DeviceActAcceptancesGet` from a local
/// peer, or `None` for any other message (and for a network peer, which the
/// normal refusal path handles). Only the verified operator app whose frame
/// carried the connection's nonce is answered; everyone else gets
/// `not_permitted`. A daemon that is not a satellite answers `not_a_satellite`.
fn act_local_reply(
    msg: &ClientMsg,
    trust: PeerTrust,
    answer_check: Option<Result<(), String>>,
    relay: Option<&Arc<super::uplink::UplinkRelay>>,
    is_satellite_daemon: bool,
    conn_key: &str,
    tx: &mpsc::UnboundedSender<ServerMsg>,
) -> Option<ServerMsg> {
    let request_id = match msg {
        ClientMsg::DeviceActAccept { request_id, .. }
        | ClientMsg::DeviceActAcceptancesGet { request_id, .. }
        | ClientMsg::FocusDeviceSendSet { request_id, .. } => request_id,
        _ => return None,
    };
    if trust.is_network() {
        return None;
    }
    let refuse = |reason: &str| {
        Some(ServerMsg::DeviceAdminError {
            request_id: request_id.clone(),
            reason: reason.to_string(),
        })
    };
    if trust != PeerTrust::OperatorApp || !matches!(answer_check, Some(Ok(()))) {
        warn!(
            ?trust,
            "a device acceptance verb was refused: not the verified operator app"
        );
        return refuse("not_permitted");
    }
    let relay = match relay {
        Some(r) if is_satellite_daemon => r,
        _ => return refuse("not_a_satellite"),
    };
    Some(match msg {
        ClientMsg::DeviceActAccept {
            device_id,
            key_id,
            accept,
            ..
        } => match relay.accept_device(device_id, key_id, *accept) {
            Ok(()) => relay.acceptances_view(Some(request_id.clone())),
            Err(reason) => ServerMsg::DeviceAdminError {
                request_id: request_id.clone(),
                reason: reason.to_string(),
            },
        },
        // The Mac's per-focus switch: effective at once, answered with the
        // focuses now switched off (the requester follows later changes).
        ClientMsg::FocusDeviceSendSet { tag, open, .. } => {
            relay.follow_acceptances(conn_key, tx);
            match relay.set_focus_gate(tag, *open) {
                Ok(closed) => ServerMsg::FocusDeviceGates { closed },
                Err(reason) => ServerMsg::DeviceAdminError {
                    request_id: request_id.clone(),
                    reason: reason.to_string(),
                },
            }
        }
        _ => {
            relay.follow_acceptances(conn_key, tx);
            relay.acceptances_view(Some(request_id.clone()))
        }
    })
}

/// The answer to `PerriDecisionsGet` / `PerriDecisionAnswer`, or `None` for any
/// other message (and for a network peer, which the normal refusal path
/// handles). Only the verified operator app may read the list (anyone else is
/// sent an empty one) or answer (anyone else, or an answer without the
/// connection's nonce, is `not_operator_app`). The operator app that asked
/// follows the list from then on. An accepted Approve / Request changes starts
/// the post; its outcome arrives as the decision's new state.
fn perri_decisions_reply(
    msg: &ClientMsg,
    trust: PeerTrust,
    answer_check: Option<Result<(), String>>,
    session_mgr: &Arc<Mutex<SessionManager>>,
    conn_key: &str,
    tx: &mpsc::UnboundedSender<ServerMsg>,
) -> Option<ServerMsg> {
    use crate::data::perri_decisions::AnswerResult;
    if !matches!(
        msg,
        ClientMsg::PerriDecisionsGet { .. } | ClientMsg::PerriDecisionAnswer { .. }
    ) || trust.is_network()
    {
        return None;
    }
    let engine = session_mgr.lock().unwrap().perri_decisions();
    match msg {
        ClientMsg::PerriDecisionsGet { request_id } => {
            let Some(engine) = engine.filter(|_| trust == PeerTrust::OperatorApp) else {
                if trust != PeerTrust::OperatorApp {
                    warn!(
                        ?trust,
                        "perri decisions were refused: not the verified operator app"
                    );
                }
                return Some(ServerMsg::PerriDecisions {
                    request_id: Some(request_id.clone()),
                    decisions: Vec::new(),
                });
            };
            engine.store().follow(conn_key, tx);
            Some(engine.store().frame(Some(request_id.clone())))
        }
        ClientMsg::PerriDecisionAnswer {
            request_id,
            decision_id,
            answer,
            ..
        } => {
            let reply = |result| ServerMsg::PerriDecisionAnswerResult {
                request_id: request_id.clone(),
                decision_id: decision_id.clone(),
                result,
            };
            if trust != PeerTrust::OperatorApp || !matches!(answer_check, Some(Ok(()))) {
                warn!(
                    ?trust,
                    "a perri decision answer was refused: not the verified operator app"
                );
                return Some(reply(AnswerResult::NotOperatorApp));
            }
            let Some(engine) = engine else {
                return Some(reply(AnswerResult::NotOpen));
            };
            engine.store().follow(conn_key, tx);
            let by = crate::data::perri_decisions::post::mac(engine.store().host());
            let result = engine.answer(decision_id, *answer, by);
            info!(
                decision = %decision_id,
                answer = answer.as_str(),
                result = result.code(),
                "perri decision answered by the operator app"
            );
            Some(reply(result))
        }
        _ => None,
    }
}

/// The answer to `PerriRunStart` / `PerriRunStop` / `PerriRunGet`, or `None`
/// for any other message (and for a network peer, which the normal refusal
/// path handles). `Some(None)`: handled, and the answer is sent later (a start
/// answers once its preflight is done, within about 5 s).
///
/// Only the verified operator app may start (with the connection's nonce: a
/// run spends money) or stop (a tightening: no nonce) a run, or read it;
/// anyone else is answered `not_operator_app` (start) or a `run: null` state.
/// The operator app that asked follows the run from then on.
fn perri_run_reply(
    msg: &ClientMsg,
    trust: PeerTrust,
    answer_check: Option<Result<(), String>>,
    session_mgr: &Arc<Mutex<SessionManager>>,
    conn_key: &str,
    tx: &mpsc::UnboundedSender<ServerMsg>,
) -> Option<Option<ServerMsg>> {
    use crate::perri_run::{RunFailure, StartResult, StartedBy};
    if !matches!(
        msg,
        ClientMsg::PerriRunStart { .. }
            | ClientMsg::PerriRunStop { .. }
            | ClientMsg::PerriRunGet { .. }
    ) || trust.is_network()
    {
        return None;
    }
    let operator = trust == PeerTrust::OperatorApp;
    let runner = session_mgr.lock().unwrap().perri_run().filter(|_| operator);
    let empty = |request_id: &str| ServerMsg::PerriRunState {
        request_id: Some(request_id.to_owned()),
        run: None,
    };
    match msg {
        ClientMsg::PerriRunStart { request_id, .. } => {
            let reply = |result| ServerMsg::PerriRunStartResult {
                request_id: request_id.clone(),
                result,
            };
            if !operator || !matches!(answer_check, Some(Ok(()))) {
                warn!(
                    ?trust,
                    "a perri run start was refused: not the verified operator app"
                );
                return Some(Some(reply(StartResult::NotOperatorApp)));
            }
            let Some(runner) = runner else {
                return Some(Some(reply(StartResult::Failed {
                    reason: RunFailure::PerriDisabled,
                })));
            };
            runner.follow(conn_key, tx);
            let tx = tx.clone();
            let request_id = request_id.clone();
            tokio::spawn(async move {
                let by = StartedBy::mac(runner.host_name());
                let result: StartResult = runner.start(by).await.into();
                info!(
                    result = result.code(),
                    "perri run start asked by the operator app"
                );
                let _ = tx.send(ServerMsg::PerriRunStartResult { request_id, result });
            });
            Some(None)
        }
        ClientMsg::PerriRunStop { request_id } => {
            let Some(runner) = runner else {
                if !operator {
                    warn!(
                        ?trust,
                        "a perri run stop was refused: not the verified operator app"
                    );
                }
                return Some(Some(empty(request_id)));
            };
            runner.follow(conn_key, tx);
            runner.stop();
            Some(Some(runner.frame(Some(request_id.clone()))))
        }
        ClientMsg::PerriRunGet { request_id } => {
            let Some(runner) = runner else {
                return Some(Some(empty(request_id)));
            };
            runner.follow(conn_key, tx);
            Some(Some(runner.frame(Some(request_id.clone()))))
        }
        _ => None,
    }
}

/// The answer to `DeviceApprovalsGet` / `DeviceApprovalsSet`, or `None` for any
/// other message (and for a network peer, which the normal refusal path
/// handles). Only the verified operator app may read or change the switch, and
/// a change needs the connection's nonce. The file is written first and the
/// change applied only if that worked (`save_failed` applies nothing); a change
/// is audited (`device_approvals_switched`) and announced to the operator-app
/// connections that follow the switch.
fn approvals_switch_reply(
    msg: &ClientMsg,
    trust: PeerTrust,
    answer_check: Option<Result<(), String>>,
    hub: &HubSlot,
    session_mgr: &Arc<Mutex<SessionManager>>,
    conn_key: &str,
    tx: &mpsc::UnboundedSender<ServerMsg>,
) -> Option<ServerMsg> {
    use super::protocol::DeviceApprovalsError;
    let (request_id, set) = match msg {
        ClientMsg::DeviceApprovalsGet { request_id } => (request_id, None),
        ClientMsg::DeviceApprovalsSet {
            request_id,
            enabled,
            ..
        } => (request_id, Some(*enabled)),
        _ => return None,
    };
    if trust.is_network() {
        return None;
    }
    let switch = hub.approvals();
    let verified =
        trust == PeerTrust::OperatorApp && (set.is_none() || matches!(answer_check, Some(Ok(()))));
    if !verified {
        warn!(
            ?trust,
            "an approvals switch verb was refused: not the verified operator app"
        );
        return Some(switch.state(
            Some(request_id.clone()),
            Some(DeviceApprovalsError::NotOperatorApp),
        ));
    }
    let Some(enabled) = set else {
        switch.follow(conn_key, tx);
        return Some(switch.state(Some(request_id.clone()), None));
    };
    let was = switch.enabled();
    if let Err(e) = switch.set(enabled) {
        warn!("the approvals switch could not be saved: nothing applied");
        switch.follow(conn_key, tx);
        return Some(switch.state(Some(request_id.clone()), Some(e)));
    }
    if was != enabled {
        info!(
            enabled,
            "approvals from devices switched by the operator app"
        );
        if let Some(broker) = session_mgr.lock().unwrap().approvals() {
            broker.record_device_approvals_switched(enabled, "operator_app");
        }
        switch.announce();
    }
    switch.follow(conn_key, tx);
    Some(switch.state(Some(request_id.clone()), None))
}

/// The answer to `DeviceDecisionsGet` / `DeviceDecisionsSet`, or `None` for any
/// other message: [`approvals_switch_reply`] for the "Decisions from devices"
/// switch. A change is audited (`device_decisions_switched`), announced to the
/// operator-app connections that follow the switch, and every active decision is
/// stamped again and broadcast, so what is said of who may answer follows it.
#[allow(clippy::too_many_arguments)]
fn decisions_switch_reply(
    msg: &ClientMsg,
    trust: PeerTrust,
    answer_check: Option<Result<(), String>>,
    hub: &HubSlot,
    session_mgr: &Arc<Mutex<SessionManager>>,
    decisions: &Arc<Mutex<DecisionRegistry>>,
    broadcast_tx: &broadcast::Sender<ServerMsg>,
    conn_key: &str,
    tx: &mpsc::UnboundedSender<ServerMsg>,
) -> Option<ServerMsg> {
    use super::protocol::DeviceDecisionsError;
    let (request_id, set) = match msg {
        ClientMsg::DeviceDecisionsGet { request_id } => (request_id, None),
        ClientMsg::DeviceDecisionsSet {
            request_id,
            enabled,
            ..
        } => (request_id, Some(*enabled)),
        _ => return None,
    };
    if trust.is_network() {
        return None;
    }
    let switch = hub.decisions();
    let verified =
        trust == PeerTrust::OperatorApp && (set.is_none() || matches!(answer_check, Some(Ok(()))));
    if !verified {
        warn!(
            ?trust,
            "a decisions switch verb was refused: not the verified operator app"
        );
        return Some(switch.state(
            Some(request_id.clone()),
            Some(DeviceDecisionsError::NotOperatorApp),
        ));
    }
    let Some(enabled) = set else {
        switch.follow(conn_key, tx);
        return Some(switch.state(Some(request_id.clone()), None));
    };
    let was = switch.enabled();
    if let Err(e) = switch.set(enabled) {
        warn!("the decisions switch could not be saved: nothing applied");
        switch.follow(conn_key, tx);
        return Some(switch.state(Some(request_id.clone()), Some(e)));
    }
    if was != enabled {
        info!(
            enabled,
            "decisions from devices switched by the operator app"
        );
        if let Some(broker) = session_mgr.lock().unwrap().approvals() {
            broker.record_device_decisions_switched(enabled, "operator_app");
        }
        switch.announce();
        let restamped = decisions.lock().unwrap().restamp_active();
        for frame in restamped {
            let _ = broadcast_tx.send(frame);
        }
    }
    switch.follow(conn_key, tx);
    Some(switch.state(Some(request_id.clone()), None))
}

/// The answer to `DeviceSessionsGet` / `DeviceSessionsSet`, or `None` for any
/// other message: [`perri_switch_reply`] for the "New sessions from devices"
/// switch. A change is audited (`device_sessions_switched`).
fn sessions_switch_reply(
    msg: &ClientMsg,
    trust: PeerTrust,
    answer_check: Option<Result<(), String>>,
    hub: &HubSlot,
    session_mgr: &Arc<Mutex<SessionManager>>,
    conn_key: &str,
    tx: &mpsc::UnboundedSender<ServerMsg>,
) -> Option<ServerMsg> {
    use super::protocol::DeviceSessionsError;
    let (request_id, set) = match msg {
        ClientMsg::DeviceSessionsGet { request_id } => (request_id, None),
        ClientMsg::DeviceSessionsSet {
            request_id,
            enabled,
            ..
        } => (request_id, Some(*enabled)),
        _ => return None,
    };
    if trust.is_network() {
        return None;
    }
    let switch = hub.sessions();
    let verified =
        trust == PeerTrust::OperatorApp && (set.is_none() || matches!(answer_check, Some(Ok(()))));
    if !verified {
        warn!(
            ?trust,
            "a new-sessions-from-devices switch verb was refused: not the verified operator app"
        );
        return Some(switch.state(
            Some(request_id.clone()),
            Some(DeviceSessionsError::NotOperatorApp),
        ));
    }
    let Some(enabled) = set else {
        switch.follow(conn_key, tx);
        return Some(switch.state(Some(request_id.clone()), None));
    };
    let was = switch.enabled();
    if let Err(e) = switch.set(enabled) {
        warn!("the new-sessions-from-devices switch could not be saved: nothing applied");
        switch.follow(conn_key, tx);
        return Some(switch.state(Some(request_id.clone()), Some(e)));
    }
    if was != enabled {
        info!(
            enabled,
            "New sessions from devices switched by the operator app"
        );
        if let Some(broker) = session_mgr.lock().unwrap().approvals() {
            broker.record_device_sessions_switched(enabled, "operator_app");
        }
        switch.announce();
    }
    switch.follow(conn_key, tx);
    Some(switch.state(Some(request_id.clone()), None))
}

/// The answer to `DevicePerriGet` / `DevicePerriSet`, or `None` for any other
/// message: [`approvals_switch_reply`] for the "Perri from devices" switch. A
/// change is audited (`device_perri_switched`) and announced to the
/// operator-app connections that follow the switch; a satellite's projection
/// publisher sees it through the switch's own watch.
fn perri_switch_reply(
    msg: &ClientMsg,
    trust: PeerTrust,
    answer_check: Option<Result<(), String>>,
    hub: &HubSlot,
    session_mgr: &Arc<Mutex<SessionManager>>,
    conn_key: &str,
    tx: &mpsc::UnboundedSender<ServerMsg>,
) -> Option<ServerMsg> {
    use super::protocol::DevicePerriError;
    let (request_id, set) = match msg {
        ClientMsg::DevicePerriGet { request_id } => (request_id, None),
        ClientMsg::DevicePerriSet {
            request_id,
            enabled,
            ..
        } => (request_id, Some(*enabled)),
        _ => return None,
    };
    if trust.is_network() {
        return None;
    }
    let switch = hub.perri();
    let verified =
        trust == PeerTrust::OperatorApp && (set.is_none() || matches!(answer_check, Some(Ok(()))));
    if !verified {
        warn!(
            ?trust,
            "a Perri-from-devices switch verb was refused: not the verified operator app"
        );
        return Some(switch.state(
            Some(request_id.clone()),
            Some(DevicePerriError::NotOperatorApp),
        ));
    }
    let Some(enabled) = set else {
        switch.follow(conn_key, tx);
        return Some(switch.state(Some(request_id.clone()), None));
    };
    let was = switch.enabled();
    if let Err(e) = switch.set(enabled) {
        warn!("the Perri-from-devices switch could not be saved: nothing applied");
        switch.follow(conn_key, tx);
        return Some(switch.state(Some(request_id.clone()), Some(e)));
    }
    if was != enabled {
        info!(enabled, "Perri from devices switched by the operator app");
        if let Some(broker) = session_mgr.lock().unwrap().approvals() {
            broker.record_device_perri_switched(enabled, "operator_app");
        }
        switch.announce();
    }
    switch.follow(conn_key, tx);
    Some(switch.state(Some(request_id.clone()), None))
}

/// The answer to `DeviceActivityQuery`, or `None` for any other message (and
/// for a network peer, which the normal refusal path handles). The verified
/// operator app whose frame carried the connection's nonce gets this Mac's
/// Device activity log (a satellite's, else a primary's own); anyone else
/// `not_permitted`.
fn activity_query_reply(
    msg: &ClientMsg,
    trust: PeerTrust,
    answer_check: Option<Result<(), String>>,
    hub: &HubCell,
) -> Option<ServerMsg> {
    let ClientMsg::DeviceActivityQuery {
        request_id,
        since_ms,
        limit,
        ..
    } = msg
    else {
        return None;
    };
    if trust.is_network() {
        return None;
    }
    let refuse = |reason: &str| {
        Some(ServerMsg::DeviceAdminError {
            request_id: request_id.clone(),
            reason: reason.to_string(),
        })
    };
    if trust != PeerTrust::OperatorApp || !matches!(answer_check, Some(Ok(()))) {
        warn!(
            ?trust,
            "a Device activity query was refused: not the verified operator app"
        );
        return refuse("not_permitted");
    }
    let log = match (hub.relay().and_then(|r| r.executor()), hub.get()) {
        (Some(exec), _) => Arc::clone(exec.log()),
        (None, Some(h)) => Arc::clone(h.act_router().log()),
        (None, None) => return refuse("not_available"),
    };
    let since = since_ms.and_then(|ms| chrono::DateTime::from_timestamp_millis(ms as i64));
    let limit = limit.map_or(500, |l| l.clamp(1, 5_000) as usize);
    Some(ServerMsg::DeviceActivity {
        request_id: request_id.clone(),
        entries: log.query(since, limit),
    })
}

/// The answer to a `DeviceAct*` verb from any peer but the primary's act path.
pub const DEVICE_ACT_ONLY_FROM_PRIMARY: &str = "device actions arrive only from the primary";

/// The answer to a `visual_show` from any peer but a paired device's own connection.
pub const VISUAL_SHOW_ONLY_FROM_DEVICE: &str = "visual_show is only for a paired iPhone or iPad";

/// Is `msg` one of the local device-admin verbs?
fn is_device_admin_verb(msg: &ClientMsg) -> bool {
    matches!(
        msg,
        ClientMsg::DevicePairStart { .. }
            | ClientMsg::DevicePairCancel { .. }
            | ClientMsg::DeviceList { .. }
            | ClientMsg::DeviceRevoke { .. }
            | ClientMsg::DeviceSetAdmin { .. }
            | ClientMsg::DeviceSetTier { .. }
    )
}

/// Is `msg` one of the Apple TV pairing verbs (the primary's local clients only)?
fn is_tv_admin_verb(msg: &ClientMsg) -> bool {
    matches!(
        msg,
        ClientMsg::DeviceTvRequests { .. }
            | ClientMsg::DeviceTvApprove { .. }
            | ClientMsg::DeviceTvDeny { .. }
            | ClientMsg::DeviceTvSetLevel { .. }
            | ClientMsg::DeviceTvProfile { .. }
    )
}

fn device_admin_request_id(msg: &ClientMsg) -> String {
    match msg {
        ClientMsg::DeviceTvRequests { request_id }
        | ClientMsg::DeviceTvApprove { request_id, .. }
        | ClientMsg::DeviceTvDeny { request_id, .. }
        | ClientMsg::DeviceTvSetLevel { request_id, .. }
        | ClientMsg::DeviceTvProfile { request_id, .. } => request_id.clone(),
        ClientMsg::DevicePairStart { request_id, .. }
        | ClientMsg::DevicePairCancel { request_id, .. }
        | ClientMsg::DeviceList { request_id }
        | ClientMsg::DeviceRevoke { request_id, .. }
        | ClientMsg::DeviceRename { request_id, .. }
        | ClientMsg::DeviceSetTier { request_id, .. }
        | ClientMsg::DeviceSetAdmin { request_id, .. } => request_id.clone(),
        _ => String::new(),
    }
}

/// What a satellite's connection is written: `Devices.hosts` cut to the
/// satellite's own record (it lists and revokes phones and iPads, and has no
/// business seeing other hosts' ids, levels or last-seen times).
fn for_satellite(msg: ServerMsg, trust: PeerTrust, device_id: Option<&str>) -> ServerMsg {
    if !matches!(trust, PeerTrust::Satellite { .. }) {
        return msg;
    }
    match msg {
        ServerMsg::Devices { devices, mut hosts } => {
            hosts.retain(|h| Some(h.id.as_str()) == device_id);
            ServerMsg::Devices { devices, hosts }
        }
        other => other,
    }
}

/// A paired device that is not an iPhone or an iPad (a watch, an unknown kind,
/// no record at all) is never written a visual (agent visuals; see
/// `visual_relay::for_device_kind`). Every other trust is unchanged.
fn for_device_kind(msg: ServerMsg, trust: PeerTrust, viewer: Viewer<'_>) -> Option<ServerMsg> {
    if trust != PeerTrust::Paired {
        return Some(msg);
    }
    let kind = viewer
        .hub
        .zip(viewer.device)
        .and_then(|(hub, device)| hub.registry().kind_of(device));
    // The auto-mode card is for the kinds that can turn it off.
    if matches!(msg, ServerMsg::PerriAutoStatus { .. })
        && !kind.is_some_and(|k| k.rules().may_stop_standing_permission)
    {
        return None;
    }
    // Open PRs are for the kinds with a screen to read them on.
    if matches!(msg, ServerMsg::ChangesDeviceState { .. })
        && !kind.is_some_and(|k| k.rules().may_see_changes)
    {
        return None;
    }
    // Whether a Mac takes new sessions is for the kinds that can start one.
    if matches!(msg, ServerMsg::DeviceSessionsCard { .. })
        && !kind.is_some_and(|k| k.rules().may_start_sessions)
    {
        return None;
    }
    crate::ipc::visual_relay::for_device_kind(msg, kind)
}

/// Who a connection's frames are written to: the paired device behind it (if
/// any) and the hub that knows what it holds.
#[derive(Clone, Copy)]
struct Viewer<'a> {
    device: Option<&'a str>,
    hub: Option<&'a DeviceHub>,
}

impl<'a> Viewer<'a> {
    fn of(origin: &'a PeerOrigin, hub: &'a HubSlot) -> Self {
        Viewer {
            device: origin.ws_device(),
            hub: hub.get().map(|h| &**h),
        }
    }
}

/// The facts the host stamped on a `DecisionRequest`, read before the trust gate
/// clears them (no peer is sent `devices_may_answer`).
fn decision_facts_of(msg: &ServerMsg) -> Option<super::act::decide::DecisionFacts> {
    match msg {
        ServerMsg::DecisionRequest {
            devices_may_answer,
            stays_on_host,
            ..
        } => Some(super::act::decide::DecisionFacts {
            may_answer: *devices_may_answer,
            stays_on_host: *stays_on_host,
        }),
        _ => None,
    }
}

/// Tell a **paired** device whether it may answer a `DecisionRequest`
/// (`you_may_answer`): the one rule `device_may_answer_decision` over the host's
/// facts, whether the device holds Act now, whether the host accepts it (for the
/// primary's own session: holding Act is accepting; for a personal satellite's:
/// that host's last acceptance report) and the device's kind. Every other trust
/// gets neither fact.
///
/// A stamp is a hint for the card, made when the frame is written: acceptance
/// can change while the request is open. A stale `true` only ever ends in a
/// refusal with its reason when the device answers, never in an action; the
/// gates are judged again on the answer.
fn with_you_may_answer(
    msg: ServerMsg,
    facts: Option<super::act::decide::DecisionFacts>,
    trust: PeerTrust,
    viewer: Viewer<'_>,
) -> ServerMsg {
    use super::act::primary::ActHub;
    let (Some(device_id), Some(hub)) = (viewer.device, viewer.hub) else {
        return msg;
    };
    stamp_you_may_answer(msg, facts, trust, |host, request_id| {
        let holds_act = hub.act_key(device_id).is_some();
        let accepted = match host {
            None => holds_act,
            // A work host's decision is answerable from here only once its card
            // was written to this device: the shell alone carries no text.
            Some(h) if hub.router().host_egress(h) == Some(super::devices::Egress::Work) => {
                hub.host_accepts_decisions(h, device_id)
                    && hub.work_card_delivered(h, request_id, device_id)
            }
            Some(h) => hub.host_accepts(h, device_id),
        };
        hub.device_kind(device_id)
            .map(|kind| (holds_act, accepted, kind))
    })
}

/// [`with_you_may_answer`] once the device's standing is known: `standing` is
/// asked for the frame's host and request id and answers (holds Act now, host accepts, kind).
/// Only a `Paired` peer is ever stamped.
fn stamp_you_may_answer(
    mut msg: ServerMsg,
    facts: Option<super::act::decide::DecisionFacts>,
    trust: PeerTrust,
    standing: impl FnOnce(Option<&str>, &str) -> Option<(bool, bool, super::devices::DeviceKind)>,
) -> ServerMsg {
    let (PeerTrust::Paired, Some(facts)) = (trust, facts) else {
        return msg;
    };
    if let ServerMsg::DecisionRequest {
        host,
        request_id,
        you_may_answer,
        ..
    } = &mut msg
    {
        *you_may_answer =
            standing(host.as_deref(), request_id).is_some_and(|(holds, accepted, kind)| {
                super::act::decide::device_may_answer_decision(facts, holds, accepted, kind)
            });
    }
    msg
}

/// What a `Paired` or `Tcp` peer's connection is written of a `DecisionRequest`:
/// without `operator_presence` (whether the operator is at the Mac) and without
/// the repository name and owner (W13). Done here, in the per-connection write
/// step, and not in `redact_for_network`: a `personal` satellite's uplink sends
/// through that function and the primary needs the presence it carries.
fn without_operator_presence(mut msg: ServerMsg, trust: PeerTrust) -> ServerMsg {
    if !matches!(
        trust,
        PeerTrust::Paired | PeerTrust::Tcp | PeerTrust::Routed
    ) {
        return msg;
    }
    if let ServerMsg::DecisionRequest {
        operator_presence,
        repo,
        repo_owner,
        ..
    } = &mut msg
    {
        *operator_presence = None;
        *repo = None;
        *repo_owner = None;
    }
    msg
}

fn wants_authored_prs(topics: &[Topic]) -> bool {
    topics.contains(&Topic::AuthoredPrs)
}

/// A session frame as a client gets it: without transcript notes unless it
/// asked for model frames (see [`wants_model`]), and never, for a network peer,
/// with the moved-here note (it names local folders).
fn without_notes_unless_model(
    msg: ServerMsg,
    topics: &[Topic],
    trust: PeerTrust,
) -> Option<ServerMsg> {
    use crate::ipc::stream_json::{Turn, TurnBlock, TurnDelta};
    let all_notes = !wants_model(topics);
    let network = trust.is_network();
    if !all_notes && !network {
        return Some(msg);
    }
    use crate::model::notes::NoteKind;
    let dropped = |b: &TurnBlock| match b {
        // "Stopped from <device>" is the transcript's record of who stopped
        // the turn, not a model note: every client keeps it.
        TurnBlock::Note {
            note_kind: NoteKind::StoppedFromDevice,
            ..
        } => false,
        // The offer of a picture rides the conversation, whatever topics the
        // client named and whatever its trust: it is how a phone learns there
        // is something to Show.
        TurnBlock::Note {
            note_kind: NoteKind::Visual,
            ..
        } => false,
        TurnBlock::Note { note_kind, .. } => {
            all_notes || (network && *note_kind == NoteKind::MovedHere)
        }
        _ => false,
    };
    let strip = |turn: &mut Turn| turn.blocks.retain(|b| !dropped(b));
    match msg {
        ServerMsg::SessionTurns {
            tag,
            mut turns,
            host,
        } => {
            turns.iter_mut().for_each(strip);
            Some(ServerMsg::SessionTurns { tag, turns, host })
        }
        ServerMsg::SessionTurnDelta {
            delta: TurnDelta::Note { block, .. },
            ..
        } if dropped(&block) => None,
        ServerMsg::SessionTurnDelta {
            tag,
            delta: TurnDelta::TurnStarted { mut turn },
            host,
        } => {
            strip(&mut turn);
            Some(ServerMsg::SessionTurnDelta {
                tag,
                delta: TurnDelta::TurnStarted { turn },
                host,
            })
        }
        other => Some(other),
    }
}

/// What a client subscribing to `Topic::Model` is replayed: the catalogue,
/// the defaults and the model state of every focus the daemon knows.
fn model_replay(session_mgr: &Arc<Mutex<SessionManager>>) -> Vec<ServerMsg> {
    let mgr = session_mgr.lock().unwrap();
    let mut frames = vec![mgr.model_hub().catalog_msg(), mgr.model_defaults_msg()];
    frames.extend(
        mgr.model_state_replay()
            .into_iter()
            .map(ServerMsg::SessionModelState),
    );
    frames
}

/// `ServerMsg::ModelRequestResult` for `outcome`.
fn model_request_result(request_id: String, outcome: ModelRequestOutcome) -> ServerMsg {
    ServerMsg::ModelRequestResult {
        request_id,
        status: outcome.status,
        code: outcome.code,
        message: outcome.message,
        warning: outcome.warning,
    }
}

/// A network peer's model mutation is refused with no side effect but one
/// `refused` activity line (the audit trail of who tried).
///
/// The peer is unauthenticated, so nothing it sent is written verbatim: the
/// focus tag only if it names a focus the daemon knows (a sensitive focus's
/// tag can embed a work item's title, so it is logged as its opaque id), the
/// agent only as that focus's own agent, the model only if the catalogue
/// offers it. Lines are rate-limited so a peer cannot flood the log.
fn log_network_model_refusal(
    msg: &ClientMsg,
    session_mgr: &Arc<Mutex<SessionManager>>,
    sensitive: &SensitiveTags,
) {
    use crate::model::activity::{
        activity_path, append, current_posture, ModelActivity, ModelActivityKind, Outcome,
    };
    use crate::model::ModelTarget;
    let kind = match msg {
        ClientMsg::SessionModelSet { .. } => ModelActivityKind::ModelSwitch,
        ClientMsg::ModelDefaultSet { .. } => ModelActivityKind::ModelDefault,
        _ => return,
    };
    if !refusal_line_allowed() {
        return;
    }
    let (tag, agent, to) = {
        let mgr = session_mgr.lock().unwrap();
        let catalog = mgr.model_catalog();
        let offered = |model: &Option<String>,
                       effort: &Option<crate::ipc::protocol::EffortChoice>| {
            model
                .as_ref()
                .filter(|m| catalog.entry(m).is_some())
                .map(|m| ModelTarget {
                    model: m.clone(),
                    effort: effort.and_then(|e| e.level()).map(str::to_owned),
                })
        };
        match msg {
            ClientMsg::SessionModelSet {
                tag, model, effort, ..
            } => {
                let (tag, agent) = known_focus(&mgr, tag);
                (tag, agent, offered(model, effort))
            }
            ClientMsg::ModelDefaultSet { model, effort, .. } => {
                (None, None, offered(model, effort))
            }
            _ => return,
        }
    };
    let tag = tag.map(|t| audit_focus_tag(&t, sensitive));
    let agent = agent
        .filter(|a| !a.is_empty())
        .unwrap_or_else(|| "claude".to_owned());
    append(
        &activity_path(),
        &ModelActivity {
            agent: agent.clone(),
            kind,
            summary: "Model change from a network client refused: requires a secure connection."
                .to_owned(),
            session_id: None,
            agent_type: Some(agent),
            focus_tag: tag,
            from: None,
            to,
            actor: "network".to_owned(),
            outcome: Outcome::Refused,
            reason: Some("requires_secure_connection".to_owned()),
            posture: current_posture(),
        },
    );
}

/// `tag` and its session's agent name, each only when the daemon knows the
/// focus: a network peer's tag is not written to the log otherwise.
fn known_focus(mgr: &SessionManager, tag: &str) -> (Option<String>, Option<String>) {
    let session = mgr.list().into_iter().find(|s| s.tag == tag);
    let known = session.is_some() || mgr.known_focus_tags().iter().any(|t| t == tag);
    (known.then(|| tag.to_owned()), session.map(|s| s.agent_name))
}

/// A network peer's task verb is refused with no side effect but one
/// `refused` activity line, rate-limited like the model one. Nothing the
/// unauthenticated peer sent is written: not the task id, and the focus tag
/// only if it names a focus the daemon knows (opaque id when sensitive).
fn log_network_task_refusal(
    msg: &ClientMsg,
    session_mgr: &Arc<Mutex<SessionManager>>,
    sensitive: &SensitiveTags,
) {
    use crate::model::activity::{
        activity_path, append_task, Outcome, TaskActivity, TaskActivityKind,
    };
    let (kind, tag, what) = match msg {
        ClientMsg::SessionTaskStop { tag, .. } => (TaskActivityKind::TaskStop, tag, "Task stop"),
        ClientMsg::SessionTaskOutput { tag, .. } => {
            (TaskActivityKind::TaskOutput, tag, "Task output read")
        }
        _ => return,
    };
    if !refusal_line_allowed() {
        return;
    }
    // A sensitive focus is named by nothing at all, not even its opaque id: the
    // line reaches network peers through the activity stream, and an id that
    // appeared only for sensitive tags would tell a guessing peer which of its
    // guesses are real (an unknown tag is logged unnamed too).
    let (tag, agent) = known_focus(&session_mgr.lock().unwrap(), tag);
    let (tag, agent) = match tag {
        Some(t) if !sensitive.tag_is_sensitive(&t) => (Some(t), agent),
        _ => (None, None),
    };
    let agent = agent
        .filter(|a| !a.is_empty())
        .unwrap_or_else(|| "claude".to_owned());
    append_task(
        &activity_path(),
        &TaskActivity {
            agent: agent.clone(),
            kind,
            summary: format!("{what} from a network client refused: requires a secure connection."),
            session_id: None,
            agent_type: Some(agent),
            focus_tag: tag,
            actor: "network".to_owned(),
            task_kind: None,
            description: None,
            outcome: Outcome::Refused,
            reason: Some("requires_secure_connection".to_owned()),
        },
    );
}

/// At most [`REFUSAL_LINES_PER_MINUTE`] network-refusal activity lines per
/// minute, daemon-wide.
fn refusal_line_allowed() -> bool {
    const REFUSAL_LINES_PER_MINUTE: u32 = 20;
    static WINDOW: Mutex<Option<(std::time::Instant, u32)>> = Mutex::new(None);
    let mut window = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    match window.as_mut() {
        Some((start, count)) if now.duration_since(*start) < std::time::Duration::from_secs(60) => {
            *count += 1;
            *count <= REFUSAL_LINES_PER_MINUTE
        }
        _ => {
            *window = Some((now, 1));
            true
        }
    }
}

/// Session tag of Fred's own session.
const FRED_TAG: &str = "fred";

/// Send `text` into Fred's session as an app-composed message (a work-item
/// send: the operator never typed it, so it cannot be taken back).
fn seed_fred(session_mgr: &Arc<Mutex<SessionManager>>, text: &str) -> WorkResult<SendOutcome> {
    let mut mgr = session_mgr.lock().unwrap();
    if !mgr.has_live_session(FRED_TAG) {
        return WorkResult::err("fred_not_running", "Fred's session is not running");
    }
    match mgr.send_app_message(FRED_TAG, text, &[], AppLabel::WorkItem) {
        Ok(()) => WorkResult::Ok(SendOutcome {
            kind: "seeded".into(),
            focus_tag: Some(FRED_TAG.into()),
            job_id: None,
        }),
        Err(e) => {
            warn!("FredSeed failed: {e:#}");
            WorkResult::err("fred_seed_failed", format!("could not send to Fred: {e}"))
        }
    }
}

/// Who a peer is, for the audit log: `{trust, pid?, exe?}`.
fn peer_json(trust: PeerTrust, peer: Option<&PeerInfo>) -> serde_json::Value {
    let mut v = serde_json::json!({
        "trust": match trust {
            PeerTrust::OperatorApp => "operator_app",
            PeerTrust::LocalOther => "local_other",
            PeerTrust::Tcp => "tcp",
            PeerTrust::Paired => "paired",
            PeerTrust::Routed => "routed",
            PeerTrust::Satellite { .. } => "satellite",
        },
    });
    if let Some(p) = peer {
        v["pid"] = serde_json::json!(p.pid);
        v["exe"] = serde_json::json!(p.exe.display().to_string());
    }
    v
}

/// Refuse an `ApprovalAnswer`: log the refusal, then send `reply` (so the peer is
/// never told "refused" before the log says so).
fn refuse_approval_answer(
    broker: Option<ApprovalBroker>,
    targeted_tx: &mpsc::UnboundedSender<ServerMsg>,
    request_id: String,
    code: AnswerRefusal,
    reply: ServerMsg,
    peer: serde_json::Value,
) {
    let tx = targeted_tx.clone();
    audit_refusal_then(
        broker,
        Some(request_id),
        code.as_str(),
        peer,
        None,
        None,
        move || {
            let _ = tx.send(reply);
        },
    );
}

/// The gate for a persisted-rule verb: the broker if the peer is the verified Mac app and its
/// nonce check passed; otherwise the refusal is logged, the peer is told no, and `None` comes back.
fn rules_change_gate(
    control: &'static str,
    trust: PeerTrust,
    answer_check: Option<Result<(), String>>,
    session_mgr: &Arc<Mutex<SessionManager>>,
    peer: Option<&PeerInfo>,
    conn_key: &str,
    targeted_tx: &mpsc::UnboundedSender<ServerMsg>,
) -> Option<ApprovalBroker> {
    let broker = session_mgr.lock().unwrap().approvals().cloned();
    let not_allowed = if trust != PeerTrust::OperatorApp {
        Some("not the verified Nostromo app".to_string())
    } else {
        match answer_check {
            Some(Ok(())) => None,
            Some(Err(why)) => Some(why),
            None => Some("not checked".to_string()),
        }
    };
    if let Some(why) = not_allowed {
        warn!(
            conn_key,
            control,
            ?trust,
            peer_pid = peer.map(|p| p.pid),
            "{control} refused: {why}"
        );
        let tx = targeted_tx.clone();
        audit_refusal_then(
            broker,
            None,
            AnswerRefusal::NotOperatorApp.as_str(),
            peer_json(trust, peer),
            None,
            Some(control.to_string()),
            move || {
                let _ = tx.send(ServerMsg::Error {
                    message: "not_operator_app: only the Nostromo app can change persisted rules"
                        .to_string(),
                });
            },
        );
        return None;
    }
    broker
}

/// A refused persisted-rule change leaves a `refusal` entry (an applied one has its own entries).
fn log_rules_change_refusal(
    broker: &ApprovalBroker,
    change: crate::approvals::broker::RulesChange,
    peer: serde_json::Value,
    control: &str,
) {
    if let Some(code) = change.refusal_code() {
        broker.record_refusal(None, code, peer, None, Some(control));
    }
}

/// Write a `refusal` audit entry on the blocking pool, then run `then` (the reply
/// to the peer), so the peer is never told "refused" before the log says so.
fn audit_refusal_then(
    broker: Option<ApprovalBroker>,
    request_id: Option<String>,
    code: &'static str,
    peer: serde_json::Value,
    channel: Option<RefusalChannel>,
    control: Option<String>,
    then: impl FnOnce() + Send + 'static,
) {
    tokio::task::spawn_blocking(move || {
        if let Some(broker) = broker {
            broker.record_refusal(
                request_id.as_deref(),
                code,
                peer,
                channel,
                control.as_deref(),
            );
        }
        then();
    });
}

/// Room left in a log page's frame for the envelope around its rows.
const LOG_PAGE_MARGIN: usize = 64 * 1024;

/// Gate for the log requests: `true` when the peer is the verified app and its nonce
/// check passed. Otherwise the asker is told why, and nothing is read.
fn log_request_allowed(
    request_id: Option<&str>,
    trust: PeerTrust,
    answer_check: Option<Result<(), String>>,
    targeted_tx: &mpsc::UnboundedSender<ServerMsg>,
) -> bool {
    let refusal = if trust.is_network() {
        Some("requires_secure_connection")
    } else if trust != PeerTrust::OperatorApp || !matches!(answer_check, Some(Ok(()))) {
        Some("not_operator_app")
    } else {
        None
    };
    match refusal {
        None => true,
        Some(code) => {
            let _ = targeted_tx.send(ServerMsg::ApprovalsLogRefused {
                code: code.to_string(),
                request_id: request_id.map(str::to_owned),
            });
            false
        }
    }
}

/// The page frame for `page`: rows stop when the encoded frame would pass
/// `MAX_FRAME_LEN` less a margin, and `next_cursor` then points after the last row kept.
fn log_page_frame(
    page: crate::approvals::audit::LogPage,
    sensitive: &SensitiveTags,
    request_id: Option<String>,
) -> ServerMsg {
    let mut rows = Vec::new();
    let mut size = 0usize;
    let mut cut = false;
    for row in page.rows {
        let wire = crate::approvals::wire::ApprovalsLogRow {
            sensitive: row
                .tag
                .as_deref()
                .is_some_and(|t| sensitive.tag_is_sensitive(t)),
            row,
        };
        let row_len = serde_json::to_vec(&wire).map_or(0, |b| b.len() + 1);
        if !rows.is_empty()
            && size + row_len > crate::ipc::protocol::MAX_FRAME_LEN - LOG_PAGE_MARGIN
        {
            cut = true;
            break;
        }
        size += row_len;
        rows.push(wire);
    }
    let next_cursor = if cut {
        rows.last().map(|r| r.row.cursor())
    } else {
        page.next_cursor
    };
    ServerMsg::ApprovalsLogPage {
        rows,
        next_cursor,
        request_id,
    }
}

/// The archive handler's view of an archive or undo frame.
fn fred_archive_request(msg: &ClientMsg) -> Option<FredArchiveRequest> {
    let (op, request_id, message_id, client_time_ms) = match msg {
        ClientMsg::FredArchive {
            request_id,
            message_id,
            committed_at_ms,
            ..
        } => (
            FredArchiveOp::Archive,
            request_id,
            message_id,
            committed_at_ms,
        ),
        ClientMsg::FredUndoArchive {
            request_id,
            message_id,
            requested_at_ms,
            ..
        } => (FredArchiveOp::Undo, request_id, message_id, requested_at_ms),
        _ => return None,
    };
    Some(FredArchiveRequest {
        op,
        request_id: request_id.clone(),
        message_id: message_id.clone(),
        client_time_ms: *client_time_ms,
    })
}

/// Audit a network peer's refused archive or undo; other frames leave nothing.
/// Each path that refuses a network peer calls this once.
fn audit_fred_archive_refusal(msg: &ClientMsg, trust: PeerTrust) {
    if let Some(request) = fred_archive_request(msg) {
        fred_archive_verbs::audit_network_refusal(&request, trust);
    }
}

/// Answer a refused request from a network peer with
/// `requires_secure_connection`, in the targeted frame that matches the
/// request (or a plain `Error` for requests that have no result frame).
fn refuse_over_network(msg: &ClientMsg, targeted_tx: &mpsc::UnboundedSender<ServerMsg>) {
    let _ = targeted_tx.send(network_refusal_reply(msg));
}

/// The refusal frame for one of the four hand-off verbs, carrying `code` only.
fn authored_pr_refusal_reply(msg: &ClientMsg, code: &str) -> ServerMsg {
    match msg {
        ClientMsg::AuthoredPrPreviewRequest { request_id, .. } => ServerMsg::AuthoredPrPreview {
            request_id: request_id.clone(),
            result: AuthoredPrResult::err(code),
        },
        ClientMsg::AuthoredPrNotify { request_id, .. } => ServerMsg::AuthoredPrNotifyResult {
            request_id: request_id.clone(),
            result: AuthoredPrResult::err(code),
        },
        ClientMsg::AuthoredPrStartSession { request_id, .. } => {
            ServerMsg::AuthoredPrStartSessionResult {
                request_id: request_id.clone(),
                result: AuthoredPrResult::err(code),
            }
        }
        ClientMsg::AuthoredPrLink { request_id, .. } => ServerMsg::AuthoredPrLinkResult {
            request_id: request_id.clone(),
            result: AuthoredPrResult::err(code),
        },
        ClientMsg::AuthoredPrMarkHandled { request_id, .. } => {
            ServerMsg::AuthoredPrMarkHandledResult {
                request_id: request_id.clone(),
                result: AuthoredPrResult::err(code),
            }
        }
        ClientMsg::AuthoredPrMerge { request_id, .. } => ServerMsg::AuthoredPrMergeResult {
            request_id: request_id.clone(),
            result: AuthoredPrResult::err(code),
        },
        _ => ServerMsg::Error {
            message: code.to_owned(),
        },
    }
}

/// The audit line for a refused hand-off verb: the verb and the code, never a
/// repo, number, tag or message.
fn log_authored_pr_refusal(msg: &ClientMsg, code: &str) {
    let verb = match msg {
        ClientMsg::AuthoredPrPreviewRequest { .. } => "preview",
        ClientMsg::AuthoredPrNotify { .. } => "notify",
        ClientMsg::AuthoredPrStartSession { .. } => "start_session",
        ClientMsg::AuthoredPrLink { .. } => "link",
        ClientMsg::AuthoredPrMarkHandled { .. } => "mark_handled",
        ClientMsg::AuthoredPrMerge { .. } => "merge",
        _ => return,
    };
    warn!(verb, code, "authored-pr verb refused");
}

fn authored_pr_code<T>(result: &AuthoredPrResult<T>) -> &str {
    match result {
        AuthoredPrResult::Ok(_) => "ok",
        AuthoredPrResult::Err(e) => e.code.as_str(),
    }
}

/// The merge verb's answer as a code: `queued` for an enqueue, else `ok` or the refusal.
fn merge_result_code(result: &AuthoredPrResult<MergeDone>) -> &str {
    match result {
        AuthoredPrResult::Ok(d) => d.code.as_deref().unwrap_or("ok"),
        AuthoredPrResult::Err(e) => e.code.as_str(),
    }
}

/// [`device_read_decision`] for a session this daemon hosts: no protected
/// repos, no `share_transcripts`, no Share, and the agent its session runs.
fn primary_read_decision(
    session_mgr: &Arc<Mutex<SessionManager>>,
    devices: &SensitiveTags,
    requested: &str,
) -> std::result::Result<String, ReadRefusal> {
    let mgr = session_mgr.lock().unwrap();
    device_read_decision(
        devices,
        ReadHost::Primary,
        &|tag| mgr.agent_of(tag),
        requested,
    )
}

/// How often a paired device's attaches are judged again when nothing has
/// signalled a change (an unreadable registry, say): the read ends within it.
const DEVICE_ATTACH_RECHECK: std::time::Duration = std::time::Duration::from_secs(1);

/// End a paired device's read of one of this daemon's sessions once it may no
/// longer read it (sharing turned off, a remote follow started, the registry
/// unreadable): judged on every sharing change and every
/// [`DEVICE_ATTACH_RECHECK`], as a satellite ends a routed attach.
fn spawn_device_attach_watch(
    session_mgr: Arc<Mutex<SessionManager>>,
    devices: SensitiveTags,
    conn_key: String,
    tx: mpsc::UnboundedSender<ServerMsg>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut changes = devices.subscribe_changes();
        let mut signalled = true;
        let mut tick = tokio::time::interval(DEVICE_ATTACH_RECHECK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                changed = changes.changed(), if signalled => signalled = changed.is_ok(),
            }
            end_unreadable_attaches(&session_mgr, &devices, &conn_key, &tx);
        }
    })
}

/// Detach `conn_key` from each session it may no longer read, then tell it
/// why. Detached first, so no frame of the session is produced for it after
/// the refusal (one already queued is dropped by the network filter, which
/// withholds the session now too).
fn end_unreadable_attaches(
    session_mgr: &Arc<Mutex<SessionManager>>,
    devices: &SensitiveTags,
    conn_key: &str,
    tx: &mpsc::UnboundedSender<ServerMsg>,
) {
    let mut mgr = session_mgr.lock().unwrap();
    for tag in mgr.tags_attached_by(conn_key) {
        let decision = device_read_decision(devices, ReadHost::Primary, &|t| mgr.agent_of(t), &tag);
        if let Err(refusal) = decision {
            mgr.detach(&tag, conn_key);
            info!(
                conn_key,
                "a paired device's read ended: the session is held"
            );
            let _ = tx.send(refusal.frame(&tag, None));
        }
    }
}

/// The frame `refuse_over_network` sends for `msg`.
fn network_refusal_reply(msg: &ClientMsg) -> ServerMsg {
    if let Some(request) = fred_archive_request(msg) {
        return fred_archive_verbs::not_operator_app_result(&request);
    }
    let refusal = WorkError::requires_secure_connection();
    match msg {
        ClientMsg::WorkDetailRequest { request_id, .. } => ServerMsg::WorkDetail {
            request_id: request_id.clone(),
            result: WorkResult::Err(refusal),
        },
        ClientMsg::StandupDayRequest { request_id, .. } => ServerMsg::StandupDay {
            request_id: request_id.clone(),
            result: WorkResult::Err(refusal),
        },
        ClientMsg::WorkSendPreviewRequest { request_id, .. } => ServerMsg::WorkSendPreview {
            request_id: request_id.clone(),
            result: WorkResult::Err(refusal),
        },
        ClientMsg::AuthoredPrPreviewRequest { .. }
        | ClientMsg::AuthoredPrNotify { .. }
        | ClientMsg::AuthoredPrStartSession { .. }
        | ClientMsg::AuthoredPrLink { .. }
        | ClientMsg::AuthoredPrMarkHandled { .. }
        | ClientMsg::AuthoredPrMerge { .. } => {
            authored_pr_refusal_reply(msg, "requires_secure_connection")
        }
        ClientMsg::WorkSend { request_id, .. } | ClientMsg::FredSeed { request_id, .. } => {
            ServerMsg::WorkSendResult {
                request_id: request_id.clone(),
                result: WorkResult::Err(refusal),
            }
        }
        ClientMsg::SessionModelSet { request_id, .. }
        | ClientMsg::ModelDefaultSet { request_id, .. } => ServerMsg::ModelRequestResult {
            request_id: request_id.clone(),
            status: crate::ipc::protocol::ModelRequestStatus::Refused,
            code: Some(refusal.code.clone()),
            message: Some(refusal.message.clone()),
            warning: None,
        },
        ClientMsg::SessionTaskStop {
            request_id,
            tag,
            task_id,
        } => ServerMsg::SessionTaskStopResult {
            request_id: request_id.clone(),
            tag: tag.clone(),
            task_id: task_id.clone(),
            outcome: crate::ipc::protocol::TaskStopOutcome::Refused,
            message: Some(format!("{}: {}", refusal.code, refusal.message)),
        },
        ClientMsg::SessionMcp {
            request_id,
            tag,
            action,
            ..
        } => ServerMsg::SessionMcpResult {
            request_id: request_id.clone(),
            tag: tag.clone(),
            action: *action,
            outcome: crate::ipc::protocol::McpOutcome::Refused,
            message: Some(format!("{}: {}", refusal.code, refusal.message)),
            servers: None,
        },
        ClientMsg::SessionTaskOutput {
            request_id,
            tag,
            task_id,
            ..
        } => ServerMsg::SessionTaskOutputResult {
            request_id: request_id.clone(),
            tag: tag.clone(),
            task_id: task_id.clone(),
            outcome: crate::ipc::protocol::TaskOutputOutcome::Refused,
            text: String::new(),
            start_offset: 0,
            end_offset: 0,
            total_bytes: 0,
            source: None,
            message: Some(format!("{}: {}", refusal.code, refusal.message)),
        },
        ClientMsg::PerriQueueAct { .. } | ClientMsg::PerriQueueHistory { .. } => {
            perri_queue_refusal(msg, &refusal.code)
        }
        ClientMsg::PerriHiddenWrite { .. } | ClientMsg::PerriHiddenHistory { .. } => {
            hidden_refusal(msg, &refusal.code)
        }
        _ => ServerMsg::Error {
            message: format!("{}: {}", refusal.code, refusal.message),
        },
    }
}

/// How the primary applies a device's change to the Perri queue: the queue's
/// handle, read when the change comes (the queue may start after the server
/// does), run to its answer on the thread the executor runs on.
///
/// The executor is synchronous and runs on a runtime worker, so the wait hands
/// that worker's other tasks to a sibling (`block_in_place`, as the GitHub
/// token read does). A current-thread runtime cannot do that without
/// stalling the queue's own run loop: the change is then `perri_off`, never
/// applied by another route. The daemon's runtime is multi-threaded.
fn primary_perri_queue_apply(
    session_mgr: Arc<Mutex<SessionManager>>,
) -> super::act::primary::PerriQueueApply {
    use crate::data::perri_curation::handle::QueueOpError;
    use tokio::runtime::{Handle, RuntimeFlavor};
    Arc::new(move |op, actor| {
        let Some(handle) = session_mgr.lock().unwrap().perri_queue_handle() else {
            return Err(QueueOpError::PerriOff);
        };
        match Handle::try_current() {
            Ok(rt) if rt.runtime_flavor() == RuntimeFlavor::MultiThread => {
                tokio::task::block_in_place(|| rt.block_on(handle.apply(op, actor)))
            }
            _ => Err(QueueOpError::PerriOff),
        }
    })
}

/// A personal satellite's `PerriHiddenWrite` or `PerriHiddenHistory`: judged
/// here against the record of the uplink it came on, then handed to the
/// queue handle exactly as the Mac's own verbs are.  Every argument is
/// checked again; the actor is recorded with `via` set to the satellite's
/// name from its record (a `via` in the frame is ignored).  Logs closed words
/// only.
fn serve_hidden_from_satellite(
    msg: ClientMsg,
    sat: Option<&(String, crate::ipc::devices::Egress)>,
    session_mgr: &Arc<Mutex<SessionManager>>,
    targeted_tx: &mpsc::UnboundedSender<ServerMsg>,
) {
    use crate::data::perri_curation::{handle::QueueOpError, SetBy, SetByKind};
    use crate::ipc::devices::Egress;
    // Only a satellite's own uplink record may write; a work satellite keeps
    // no states and is told so.
    let refuse = |code: &str| {
        warn!(code, "perri hidden verb refused");
        let _ = targeted_tx.send(hidden_refusal(&msg, code));
    };
    let Some((host, egress)) = sat else {
        return refuse("not_permitted");
    };
    if *egress != Egress::Personal {
        return refuse(QueueOpError::NotOnThisMac.code());
    }
    let handle = session_mgr.lock().unwrap().perri_queue_handle();
    let tx = targeted_tx.clone();
    match msg {
        ClientMsg::PerriHiddenWrite {
            request_id,
            op,
            repo,
            number,
            reason,
            deferred_to,
            until,
            resurface_on_new_head,
            until_head_changes,
            actor,
        } => {
            let host = host.clone();
            let op = perri_queue_op(
                op,
                repo,
                number,
                reason,
                deferred_to,
                until,
                resurface_on_new_head,
                until_head_changes,
            );
            tokio::spawn(async move {
                let result = match (handle, op) {
                    (_, Err(e)) => Err(e),
                    (None, Ok(_)) => Err(QueueOpError::PerriOff),
                    (Some(h), Ok(op)) => {
                        // The satellite says who; the primary says where it
                        // came through.
                        if !matches!(
                            actor.kind,
                            SetByKind::Operator | SetByKind::Perri | SetByKind::Import
                        ) {
                            Err(QueueOpError::InvalidArgs("actor"))
                        } else {
                            let by = SetBy {
                                kind: actor.kind,
                                label: clean_label(&actor.label),
                                via: None,
                            }
                            .via(&host);
                            h.apply(op, by).await
                        }
                    }
                };
                let reply = match result {
                    Ok(applied) => ServerMsg::PerriHiddenWriteResult {
                        request_id,
                        outcome: "ok".to_owned(),
                        revision: applied.revision,
                        group: Some(applied.row_group),
                    },
                    Err(e) => ServerMsg::PerriHiddenWriteResult {
                        request_id,
                        outcome: e.code().to_owned(),
                        revision: None,
                        group: None,
                    },
                };
                if let ServerMsg::PerriHiddenWriteResult { outcome, .. } = &reply {
                    debug!(outcome = outcome.as_str(), "perri hidden write answered");
                }
                let _ = tx.send(reply);
            });
        }
        ClientMsg::PerriHiddenHistory {
            request_id,
            repo,
            number,
        } => {
            tokio::spawn(async move {
                let result = match handle {
                    None => Err(QueueOpError::PerriOff),
                    Some(h) => h.history(&repo, number).await,
                };
                let reply = match result {
                    Ok(entries) => ServerMsg::PerriHiddenHistoryResp {
                        request_id,
                        entries,
                        outcome: "ok".to_owned(),
                    },
                    Err(e) => ServerMsg::PerriHiddenHistoryResp {
                        request_id,
                        entries: Vec::new(),
                        outcome: e.code().to_owned(),
                    },
                };
                let _ = tx.send(reply);
            });
        }
        _ => {}
    }
}

/// An actor's label as the primary records it: one line, no characters a
/// person cannot see, at most 64 scalars.
fn clean_label(label: &str) -> String {
    label
        .chars()
        .filter(|c| !c.is_control() && !crate::approvals::device::is_hidden_char(*c))
        .take(64)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// The refusal frame for a satellite's manual-state verb: a code, nothing else.
fn hidden_refusal(msg: &ClientMsg, code: &str) -> ServerMsg {
    match msg {
        ClientMsg::PerriHiddenHistory { request_id, .. } => ServerMsg::PerriHiddenHistoryResp {
            request_id: request_id.clone(),
            entries: Vec::new(),
            outcome: code.to_owned(),
        },
        ClientMsg::PerriHiddenWrite { request_id, .. } => ServerMsg::PerriHiddenWriteResult {
            request_id: request_id.clone(),
            outcome: code.to_owned(),
            revision: None,
            group: None,
        },
        _ => ServerMsg::Error {
            message: code.to_owned(),
        },
    }
}

/// The refusal frame for a Perri queue verb: a code, nothing else.
fn perri_queue_refusal(msg: &ClientMsg, code: &str) -> ServerMsg {
    match msg {
        ClientMsg::PerriQueueHistory { request_id, .. } => ServerMsg::PerriQueueHistoryResp {
            request_id: request_id.clone(),
            entries: Vec::new(),
            outcome: code.to_owned(),
        },
        ClientMsg::PerriQueueAct { request_id, .. } => ServerMsg::PerriQueueActResult {
            request_id: request_id.clone(),
            outcome: code.to_owned(),
            revision: None,
            group: None,
        },
        _ => ServerMsg::Error {
            message: code.to_owned(),
        },
    }
}

/// The op a `PerriQueueAct` names.  An argument the verb does not take, or a
/// verb this daemon does not know, is `invalid_args`; the values are checked
/// when the op is applied.
#[allow(clippy::too_many_arguments)]
fn perri_queue_op(
    verb: crate::ipc::protocol::PerriQueueVerb,
    repo: String,
    number: u64,
    reason: Option<String>,
    deferred_to: Option<String>,
    until: Option<String>,
    resurface_on_new_head: Option<bool>,
    until_head_changes: Option<bool>,
) -> Result<
    crate::data::perri_curation::handle::QueueOp,
    crate::data::perri_curation::handle::QueueOpError,
> {
    use crate::data::perri_curation::{handle::QueueOp, validate};
    use crate::ipc::protocol::PerriQueueVerb;
    let given: Vec<&str> = [
        ("reason", reason.is_some()),
        ("deferred_to", deferred_to.is_some()),
        ("until", until.is_some()),
        ("resurface_on_new_head", resurface_on_new_head.is_some()),
        ("until_head_changes", until_head_changes.is_some()),
    ]
    .into_iter()
    .filter(|(_, present)| *present)
    .map(|(name, _)| name)
    .collect();
    let allowed: &[&str] = match verb {
        PerriQueueVerb::Defer => &["reason", "deferred_to", "until", "resurface_on_new_head"],
        PerriQueueVerb::Ignore => &["reason", "until", "until_head_changes"],
        PerriQueueVerb::Hold => &["reason", "until"],
        PerriQueueVerb::Unhide => &[],
        PerriQueueVerb::Unknown => {
            return Err(crate::data::perri_curation::handle::QueueOpError::InvalidArgs("op"))
        }
    };
    validate::known_arguments(&given, allowed)?;
    let reason = reason.unwrap_or_default();
    Ok(match verb {
        PerriQueueVerb::Defer => QueueOp::Defer {
            repo,
            number,
            reason,
            deferred_to,
            until,
            resurface_on_new_head,
        },
        PerriQueueVerb::Ignore => QueueOp::Ignore {
            repo,
            number,
            reason,
            until,
            until_head_changes,
        },
        PerriQueueVerb::Hold => QueueOp::Hold {
            repo,
            number,
            reason,
            until,
        },
        PerriQueueVerb::Unhide | PerriQueueVerb::Unknown => QueueOp::Unhide { repo, number },
    })
}

/// The answer to a `PerriQueueAct`: `ok` with the revision and group, or the
/// refusal's code.
fn perri_queue_act_result(
    request_id: String,
    result: Result<
        crate::data::perri_curation::handle::Applied,
        crate::data::perri_curation::handle::QueueOpError,
    >,
) -> ServerMsg {
    match result {
        Ok(applied) => ServerMsg::PerriQueueActResult {
            request_id,
            outcome: "ok".to_owned(),
            revision: applied.revision,
            group: Some(applied.row_group),
        },
        Err(e) => ServerMsg::PerriQueueActResult {
            request_id,
            outcome: e.code().to_owned(),
            revision: None,
            group: None,
        },
    }
}

// ── retained-message cache ────────────────────────────────────────────────────

/// Key under which a broadcast frame is remembered, or `None` if it is not
/// retained. Only the latest frame per key is kept.
fn retain_key(msg: &ServerMsg) -> Option<String> {
    // What a satellite published is kept per host (and per focus where the
    // frame is), so one host's snapshot never replaces another's. The daemon's
    // own frames (no host) are not retained here.
    let tagged = |kind: &str, host: &Option<String>, tag: Option<&str>| {
        host.as_ref()
            .map(|h| format!("host:{h}:{kind}:{}", tag.unwrap_or("")))
    };
    match msg {
        ServerMsg::MotherJobs { host, .. } => return tagged("mother_jobs", host, None),
        ServerMsg::MotherStatusline(s) => return tagged("mother_status", &s.host, None),
        ServerMsg::PerriState { tag, host, .. } => return tagged("perri", host, Some(tag)),
        ServerMsg::SessionState { tag, host, .. } => {
            return tagged("session_state", host, Some(tag))
        }
        ServerMsg::SessionBridge { tag, host, .. } => {
            return tagged("session_bridge", host, Some(tag))
        }
        ServerMsg::ApprovalPending { tag, host, .. } => {
            return tagged("approvals", host, Some(tag))
        }
        ServerMsg::TrackerSummary { tag, host, .. } => return tagged("tracker", host, Some(tag)),
        ServerMsg::FocusRegistryUpdated { host, .. } => return tagged("focuses", host, None),
        ServerMsg::PerriDeviceState { host, .. } => {
            return tagged(PERRI_DEVICE_RETAIN_KIND, host, None)
        }
        // The primary's own is kept apart: no satellite's rules purge it.
        ServerMsg::ChangesDeviceState { local: true, .. } => {
            return Some(format!("{CHANGES_RETAIN_KIND}:own"))
        }
        ServerMsg::ChangesDeviceState { host, .. } => {
            return tagged(CHANGES_RETAIN_KIND, host, None)
        }
        // Dropped with the host's link (`purge_host_retained`): a card of a Mac
        // that is away would say auto mode is on when nobody can tell.
        ServerMsg::PerriAutoStatus { host, .. } => return tagged("perri_auto", host, None),
        // Dropped with the link too: `hosts` already says the Mac is away.
        ServerMsg::DeviceSessionsCard { host, .. } => return tagged("device_sessions", host, None),
        _ => {}
    }
    match msg {
        ServerMsg::Hosts { .. } => Some("hosts".to_string()),
        ServerMsg::FredState { .. } => Some("fred".to_string()),
        // The latest Slack state is replayed to a late local subscriber; the
        // targeted conversation and result frames are never retained.
        ServerMsg::SlackState { .. } => Some("fred:slack".to_string()),
        ServerMsg::TeriState { .. } => Some("teri".to_string()),
        ServerMsg::WorkSourceStatus { status } => {
            Some(format!("status:{}", status.source.as_str()))
        }
        ServerMsg::WorkSnapshot { source, group, .. } => Some(format!(
            "work:{}:{}",
            source.as_str(),
            group.as_deref().unwrap_or("")
        )),
        ServerMsg::TeriPicks { .. } => Some("picks".to_string()),
        ServerMsg::StandupState { .. } => Some("standup".to_string()),
        // Replayed to a local client that subscribes after the last change.
        ServerMsg::MotherNoticeState { .. } => Some("mother_notice_state".to_string()),
        ServerMsg::AuthoredPrs { .. } => Some("authored_prs".to_string()),
        _ => None,
    }
}

/// Retained frames a client subscribed to `topics` should be replayed, minus
/// those it was already subscribed to under `already` (`None` = a first
/// subscribe, nothing was delivered yet).
fn retained_matching(
    retained: &RetainedCache,
    topics: &[Topic],
    already: Option<&[Topic]>,
) -> Vec<ServerMsg> {
    retained
        .lock()
        .unwrap()
        .values()
        .filter(|m| {
            message_matches_topics(m, topics)
                && already.is_none_or(|old| !message_matches_topics(m, old))
        })
        .cloned()
        .collect()
}

/// Update the retained cache for one broadcast frame: remember the latest
/// frame per key, and forget what the source says is gone — a group that
/// reports no items, and every group of a source that is no longer configured.
///
/// Returns what the caller must tell devices (see [`Retention`]).
fn apply_retention(cache: &mut BTreeMap<String, ServerMsg>, msg: ServerMsg) -> Retention {
    let mut out = Retention::default();
    match &msg {
        ServerMsg::WorkSnapshot { items, .. } if items.is_empty() => {
            if let Some(key) = retain_key(&msg) {
                cache.remove(&key);
            }
            return out;
        }
        ServerMsg::WorkSourceStatus { status } if status.state == SourceState::NotConfigured => {
            let prefix = format!("work:{}:", status.source.as_str());
            cache.retain(|key, _| !key.starts_with(&prefix));
        }
        // The device list after any change: a satellite's kept Perri projection
        // goes once it is revoked or removed (or is no longer personal), even
        // while it is away (its link drop kept it).
        ServerMsg::Devices { devices, hosts } => {
            let personal: std::collections::HashSet<&str> = devices
                .iter()
                .chain(hosts)
                .filter(|d| {
                    d.kind.is_satellite()
                        && d.revoked_at.is_none()
                        && d.egress.unwrap_or_default() == super::devices::Egress::Personal
                })
                .map(|d| d.name.as_str())
                .collect();
            let suffix = format!(":{PERRI_DEVICE_RETAIN_KIND}:");
            let changes_suffix = format!(":{CHANGES_RETAIN_KIND}:");
            let active: std::collections::HashSet<&str> = devices
                .iter()
                .chain(hosts)
                .filter(|d| d.kind.is_satellite() && d.revoked_at.is_none())
                .map(|d| d.name.as_str())
                .collect();
            cache.retain(|key, kept| {
                let Some(rest) = key.strip_prefix("host:") else {
                    return true;
                };
                if let Some(host) = rest.strip_suffix(&suffix) {
                    return personal.contains(host);
                }
                let Some(host) = rest.strip_suffix(&changes_suffix) else {
                    return true;
                };
                // A work Mac keeps the one frame that says its PRs stay there.
                personal.contains(host)
                    || (active.contains(host)
                        && matches!(
                            kept,
                            ServerMsg::ChangesDeviceState {
                                gate: ChangesGate::StaysOnHost,
                                ..
                            }
                        ))
            });
        }
        // A satellite's focus list is also its retraction: a focus it no longer
        // lists under that tag (kept on its Mac, or re-held, and now published
        // under an opaque id) takes its retained per-focus frames with it, so
        // the primary never replays them under the real tag. A built-in's are
        // never listed and are the dedicated tabs' data: they stay.
        ServerMsg::FocusRegistryUpdated {
            focuses,
            host: Some(host),
        } => {
            let listed: std::collections::HashSet<&str> =
                focuses.iter().map(|f| f.tag.as_str()).collect();
            let prefix = format!("host:{host}:");
            out.zeroed = remove_retained(cache, |key| {
                let Some(rest) = key.strip_prefix(&prefix) else {
                    return false;
                };
                let mut parts = rest.splitn(2, ':');
                let (kind, tag) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                let per_focus = matches!(
                    kind,
                    "perri" | "session_state" | "session_bridge" | "approvals" | "tracker"
                );
                per_focus && !listed.contains(tag) && !crate::ipc::peer::is_builtin_focus(tag, "")
            })
            .into_iter()
            .map(|tag| (host.clone(), tag))
            .collect();
        }
        _ => {}
    }
    if let Some(key) = retain_key(&msg) {
        // A zero count for a key not held is nothing to remember: it is the
        // announcement of a removal, and storing it would bring the key back.
        if matches!(&msg, ServerMsg::ApprovalPending { count: 0, .. }) && !cache.contains_key(&key)
        {
            return out;
        }
        // A satellite's frames are bounded per host: past the cap a new key
        // is not kept (an existing one is still replaced).
        if let Some(rest) = key.strip_prefix("host:") {
            let prefix = format!("host:{}:", rest.split(':').next().unwrap_or(""));
            let held = cache.keys().filter(|k| k.starts_with(&prefix)).count();
            if held >= MAX_RETAINED_PER_HOST && !cache.contains_key(&key) {
                // A held approval is never the frame dropped: it takes the
                // place of a per-focus frame. Never the focus list, the Mother
                // keys or another approval.
                let held_approval =
                    matches!(&msg, ServerMsg::ApprovalPending { count, .. } if *count > 0);
                let victim = held_approval
                    .then(|| {
                        cache
                            .keys()
                            .find(|k| {
                                k.strip_prefix(&prefix).is_some_and(|rest| {
                                    ["session_state:", "session_bridge:", "perri:", "tracker:"]
                                        .iter()
                                        .any(|kind| rest.starts_with(kind))
                                })
                            })
                            .cloned()
                    })
                    .flatten();
                match victim {
                    Some(victim) => {
                        cache.remove(&victim);
                    }
                    None => {
                        out.cap_refused =
                            Some(prefix.trim_end_matches(':')["host:".len()..].to_string());
                        return out;
                    }
                }
            }
        }
        cache.insert(key, msg);
    }
    out
}

/// What [`apply_retention`] leaves for its caller to act on.
#[derive(Default)]
struct Retention {
    /// (host, tag) pairs whose retained approvals frame, last saying a count
    /// above zero, was removed: devices must be told `0`.
    zeroed: Vec<(String, String)>,
    /// The host whose new key was refused at [`MAX_RETAINED_PER_HOST`].
    cap_refused: Option<String>,
}

/// Remove every retained key `drop_key` selects. Returns the tags of the removed
/// `approvals` keys whose last frame had a count above zero.
fn remove_retained(
    cache: &mut BTreeMap<String, ServerMsg>,
    drop_key: impl Fn(&str) -> bool,
) -> Vec<String> {
    let mut zeroed = Vec::new();
    cache.retain(|key, msg| {
        if !drop_key(key) {
            return true;
        }
        if let ServerMsg::ApprovalPending { tag, count, .. } = msg {
            if *count > 0 {
                zeroed.push(tag.clone());
            }
        }
        false
    });
    zeroed
}

/// The frame that tells devices a (host, tag) no longer holds any approval.
/// Sent through the broadcast channel like every other frame.
fn approval_zero(host: &str, tag: String) -> ServerMsg {
    ServerMsg::ApprovalPending {
        tag,
        count: 0,
        host: Some(host.to_string()),
        devices_may_answer: false,
        agent_class: None,
        repo: None,
        repo_owner: None,
    }
}

/// Forget every retained frame a satellite published. Devices are told nothing:
/// a link drop is not an answer, and the push engine, which reads the same
/// channel, must not see a count go to zero (it would withdraw the alert and
/// alert again on reconnect).
/// The retained kind of a host's `perri_device_state`.
const PERRI_DEVICE_RETAIN_KIND: &str = "perri_device";

/// The retained kind of a host's `changes_device_state`.
const CHANGES_RETAIN_KIND: &str = "changes_device";

/// Forget what `host` published, when its link goes away. Its last
/// `perri_device_state` and `changes_device_state` are kept while `host` is
/// still an active personal satellite ([`keeps_perri_device`]): a device still shows its last cards,
/// marked not current by the `hosts` frame (the host is away), and a review
/// that was running when the Mac went to sleep reads as such. A revoked or
/// removed host (or one that is no longer personal) keeps nothing.
pub(super) fn purge_host_retained(retained: &RetainedCache, host: &str, keep_perri_device: bool) {
    let prefix = format!("host:{host}:");
    let keep =
        [PERRI_DEVICE_RETAIN_KIND, CHANGES_RETAIN_KIND].map(|kind| format!("host:{host}:{kind}:"));
    retained
        .lock()
        .unwrap()
        .retain(|key, _| !key.starts_with(&prefix) || (keep_perri_device && keep.contains(key)));
}

/// Is `host` still an active `personal` satellite in `registry` (so its last
/// Perri projection outlives a dropped link)?
pub(super) fn keeps_perri_device(registry: &super::devices::DeviceRegistry, host: &str) -> bool {
    registry
        .satellite_last_seen()
        .iter()
        .any(|s| s.host == host && !s.work)
}

/// Retained frames kept for one satellite.
const MAX_RETAINED_PER_HOST: usize = 512;

/// Least time between two `republish` bumps from [`retain_broadcasts`]. Each
/// bump makes every poller re-send its frames, so one per lag would feed the
/// very overload that caused the lag. Two seconds lets a burst drain, and is the
/// longest a cleared cache waits for its refill.
const REPUBLISH_MIN_GAP: std::time::Duration = std::time::Duration::from_secs(2);

/// Remember the latest retained frame per key until the broadcast channel closes.
///
/// If this task falls behind the channel it cannot know which retained frames
/// it missed (including a removal), so it clears the cache rather than serve
/// state it can no longer vouch for, and asks every source to publish again so
/// the cache is repopulated: a Mac that reconnects after a lag must not wait
/// for a source to change on its own before it is replayed anything.
///
/// Two kinds of source: the work service (refreshed here) and the pollers that
/// own the retained `fred`/`teri` frames (poked through `republish`).
/// Lag-triggered refreshes are coalesced: at most one runs at a time, and a
/// burst of lags during it costs one more run, not one per lag.
///
/// So are the `republish` bumps: the first lag bumps at once, and lags within
/// [`REPUBLISH_MIN_GAP`] of the last bump share one more when the gap ends, so
/// the cache is always refilled after the last lag. The clear never waits.
async fn retain_broadcasts(
    mut rx: broadcast::Receiver<ServerMsg>,
    cache: RetainedCache,
    republish: tokio::sync::watch::Sender<u64>,
    tx: broadcast::Sender<ServerMsg>,
) {
    // Hosts already warned about for hitting the cap on this connection.
    let mut warned: HashSet<String> = HashSet::new();
    let resync = Arc::new(Mutex::new(Resync::Idle));
    let bump = || republish.send_modify(|generation| *generation = generation.wrapping_add(1));
    // The end of the gap after the last bump, and whether a bump waits for it.
    let mut gap_ends = tokio::time::Instant::now();
    let mut pending = false;
    loop {
        tokio::select! {
            received = rx.recv() => match received {
                Ok(msg) => {
                    let mut held = cache.lock().unwrap();
                    // A host whose frames were purged (its link dropped) may be
                    // warned about again on its next connection.
                    warned.retain(|host| {
                        let prefix = format!("host:{host}:");
                        held.range(prefix.clone()..).next().is_some_and(|(k, _)| k.starts_with(&prefix))
                    });
                    let done = apply_retention(&mut held, msg);
                    drop(held);
                    for (host, tag) in done.zeroed {
                        let _ = tx.send(approval_zero(&host, tag));
                    }
                    if let Some(host) = done.cap_refused {
                        if warned.insert(host.clone()) {
                            warn!(host = %host, cap = MAX_RETAINED_PER_HOST, "satellite is at its retained-frame cap; new frames are not kept");
                        }
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    warn!("retained-message cache lagged {n} broadcast messages; clearing it and refreshing the sources");
                    cache.lock().unwrap().clear();
                    warned.clear();
                    let now = tokio::time::Instant::now();
                    pending = now < gap_ends;
                    if !pending {
                        bump();
                        gap_ends = now + REPUBLISH_MIN_GAP;
                    }
                    request_work_resync(&resync);
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
            _ = tokio::time::sleep_until(gap_ends), if pending => {
                bump();
                pending = false;
                gap_ends = tokio::time::Instant::now() + REPUBLISH_MIN_GAP;
            }
        }
    }
}

/// Keep the set of held Mother jobs current from the `MotherJobs` frames the daemon broadcasts.
/// A lagged receiver just carries on: the next frame (the poller sends one every two seconds)
/// replaces the set.
async fn track_held_mother_jobs(mut rx: broadcast::Receiver<ServerMsg>, held: HeldMotherJobs) {
    loop {
        match rx.recv().await {
            // Only the daemon's own jobs: a satellite's are not held here.
            Ok(ServerMsg::MotherJobs { jobs, host: None }) => {
                let ids = jobs
                    .iter()
                    .filter(|j| j.open_decision().is_some())
                    .map(|j| j.id.clone())
                    .collect();
                *held.lock().unwrap() = ids;
            }
            Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}

/// State of the lag-triggered work refresh.
#[derive(Debug, PartialEq, Eq)]
enum Resync {
    Idle,
    /// A refresh is in flight.
    Running,
    /// A refresh is in flight and another lag arrived meanwhile: run once more.
    RunAgain,
}

/// Refresh the work sources, unless a refresh is already in flight, in which
/// case ask it to run once more when it finishes.
fn request_work_resync(state: &Arc<Mutex<Resync>>) {
    {
        let mut st = state.lock().unwrap();
        match *st {
            Resync::Idle => *st = Resync::Running,
            Resync::Running | Resync::RunAgain => {
                *st = Resync::RunAgain;
                return;
            }
        }
    }
    let state = Arc::clone(state);
    tokio::spawn(async move {
        loop {
            let service = work_service();
            if let Err(e) = service.refresh(None, true).await {
                debug!(code = %e.code, "retention resync: refresh not performed");
            }
            if let Err(e) = service.refresh_picks("retention_lag").await {
                debug!(code = %e.code, "retention resync: picks refresh not performed");
            }
            let mut st = state.lock().unwrap();
            if *st == Resync::RunAgain {
                *st = Resync::Running;
                continue;
            }
            *st = Resync::Idle;
            break;
        }
    });
}

/// Snapshot one focus's activity streams into their wire form.
fn activity_streams_wire(mgr: &SessionManager, tag: &str) -> Vec<ActivityStreamWire> {
    mgr.activity_streams_for_focus(tag)
        .into_iter()
        .map(|s| ActivityStreamWire {
            agent_id: s.agent_id,
            agent_type: s.agent_type,
            parent_agent_id: s.parent_agent_id,
            events: s.events,
            finished: s.finished,
        })
        .collect()
}

// ── topic filter ──────────────────────────────────────────────────────────────

/// A client that subscribed with an empty topic list gets everything — the
/// rule `message_matches_topics` applies to broadcasts. Attach-replay gates
/// must use this too, or a client (iOS sends `topics: []`) silently receives
/// live broadcasts for a topic it was never replayed.
fn subscribed(topics: &[Topic], topic: Topic) -> bool {
    topics.is_empty() || topics.contains(&topic)
}

/// Does this broadcast go to a connection with these topics, which does or does
/// not present approvals (is the verified Mac app and subscribed with
/// `renders_approvals`)? The approval frames that carry a command go to
/// presenters and nobody else; the count also goes to a `decision` subscriber
/// and to an everything-subscriber. Network redaction still applies after this
/// (see [`outbound`]).
fn deliver_broadcast(msg: &ServerMsg, topics: &[Topic], presents_approvals: bool) -> bool {
    (presents_approvals && is_approval_frame(msg)) || message_matches_topics(msg, topics)
}

fn is_approval_frame(msg: &ServerMsg) -> bool {
    matches!(
        msg,
        ServerMsg::ApprovalRequest { .. }
            | ServerMsg::ApprovalsSnapshot { .. }
            | ServerMsg::ApprovalResolved { .. }
            | ServerMsg::ApprovalSessionRules { .. }
            | ServerMsg::ApprovalRules { .. }
            | ServerMsg::ApprovalGuardBlocked { .. }
            | ServerMsg::ApprovalPreview { .. }
            | ServerMsg::ApprovalAnswerRefused { .. }
            | ServerMsg::ApprovalPending { .. }
    )
}

pub(super) fn message_matches_topics(msg: &ServerMsg, topics: &[Topic]) -> bool {
    match msg {
        // Presenters only (see `deliver_broadcast`): never by topic.
        ServerMsg::ApprovalRequest { .. }
        | ServerMsg::ApprovalsSnapshot { .. }
        | ServerMsg::ApprovalResolved { .. }
        | ServerMsg::ApprovalSessionRules { .. }
        | ServerMsg::ApprovalRules { .. }
        | ServerMsg::ApprovalGuardBlocked { .. }
        | ServerMsg::ApprovalPreview { .. }
        | ServerMsg::ApprovalAnswerRefused { .. }
        // Targeted replies to the operator app's log requests: no broadcast path carries them.
        | ServerMsg::ApprovalsLogPage { .. }
        | ServerMsg::ApprovalsLogDetail { .. }
        | ServerMsg::ApprovalsLogRefused { .. }
        | ServerMsg::SessionPermissionRequest { .. } => false,
        // The count: for anyone who follows decisions (an empty list included).
        ServerMsg::ApprovalPending { .. } => subscribed(topics, Topic::Decision),
        // Which sessions wait for a Claude sign-in: every local subscriber, whatever
        // its topics (like `Error`). A network peer never gets it (`LocalOnly`).
        ServerMsg::ClaudeLoginState { .. } => true,
        // Sent to the operator app's connection directly, never broadcast.
        ServerMsg::SessionAutostartState { .. } => false,
        // The keep-awake state: every local subscriber (a network peer never gets it).
        ServerMsg::KeepAwakeState { .. } => true,
        // Sent to `devices` followers directly, never broadcast.
        ServerMsg::UplinkSecurityState { .. } => false,
        ServerMsg::Activity(_)
        | ServerMsg::ActivitySnapshot { .. }
        | ServerMsg::ActivityHealth { .. } => subscribed(topics, Topic::Activity),
        ServerMsg::MotherJobs { .. } => subscribed(topics, Topic::MotherJobs),
        ServerMsg::MotherStatusline(_) => subscribed(topics, Topic::MotherStatusline),
        ServerMsg::MotherAwaitDetected(_) => subscribed(topics, Topic::MotherJobs),
        ServerMsg::MotherNoticeState { .. } => subscribed(topics, Topic::MotherJobs),
        // Only to a client that names the topic: the empty list does not include it.
        ServerMsg::AuthoredPrs { .. } => wants_authored_prs(topics),
        // The device list: only to a client that names the topic.
        ServerMsg::Devices { .. } => topics.contains(&Topic::Devices),
        // An Apple TV request opened, closed or expired: the same followers ask again.
        ServerMsg::DeviceTvRequestsChanged { .. } => topics.contains(&Topic::Devices),
        // The replies are targeted, never broadcast.
        ServerMsg::DeviceTvRequestsResp { .. }
        | ServerMsg::DeviceTvApproveResp { .. }
        | ServerMsg::DeviceTvProfileResp { .. } => false,
        // The connected-host list: every subscriber, whatever its topics.
        ServerMsg::Hosts { .. } => true,
        // The other admin frames and the pairing replies are targeted, never broadcast.
        ServerMsg::DevicePairing { .. }
        | ServerMsg::DevicePairOutcome { .. }
        | ServerMsg::DeviceRevoked { .. }
        | ServerMsg::DeviceRenamed { .. }
        | ServerMsg::DeviceAdminLevel { .. }
        | ServerMsg::HostUnavailable { .. }
        // The Act tier's frames are targeted: to one device, to one personal
        // satellite or to one local operator-app connection. Never broadcast.
        | ServerMsg::DeviceActOffer { .. }
        | ServerMsg::DeviceActState { .. }
        | ServerMsg::DeviceActRoster { .. }
        | ServerMsg::DeviceActAcceptances { .. }
        | ServerMsg::DeviceActResult { .. }
        | ServerMsg::DeviceActAudit { .. }
        | ServerMsg::DeviceActivity { .. }
        | ServerMsg::DeviceApprovalsState { .. }
        | ServerMsg::DeviceDecisionsState { .. }
        | ServerMsg::PerriDecisions { .. }
        | ServerMsg::PerriDecisionAnswerResult { .. }
        | ServerMsg::PerriRunStartResult { .. }
        | ServerMsg::PerriRunState { .. }
        | ServerMsg::PerriAutoState { .. }
        | ServerMsg::PerriAutoLogRows { .. }
        | ServerMsg::PairOffer { .. }
        | ServerMsg::Paired { .. }
        | ServerMsg::PairRefused { .. }
        | ServerMsg::Unauthorized { .. }
        | ServerMsg::PushSentLog { .. }
        | ServerMsg::PushWaiting { .. }
        | ServerMsg::PushDetail { .. }
        | ServerMsg::PushStatus(_)
        | ServerMsg::DeviceUnpaired => false,
        // A refusal is targeted; the broadcast exceptions are the two fixed
        // alerts that an Act raise was voided (two devices answered, or three
        // bad proofs), which every admin client hears.
        ServerMsg::DeviceAdminError { request_id, reason } => {
            request_id.is_empty()
                && (reason == crate::ipc::device_hub::ACT_CONTESTED_REASON
                    || reason == crate::ipc::device_hub::ACT_BAD_PROOFS_REASON)
        }
        ServerMsg::MotherPeek { .. } => subscribed(topics, Topic::MotherPeek),
        ServerMsg::TeriState { .. } => subscribed(topics, Topic::Teri),
        ServerMsg::WorkSourceStatus { .. }
        | ServerMsg::WorkSnapshot { .. }
        | ServerMsg::StandupState { .. }
        | ServerMsg::StandupDay { .. }
        | ServerMsg::TeriPicks { .. } => subscribed(topics, Topic::Work),
        ServerMsg::FocusRegistryUpdated { .. } => subscribed(topics, Topic::Focuses),
        ServerMsg::PerriState { .. } | ServerMsg::PerriDeviceState { .. } => {
            subscribed(topics, Topic::Perri)
        }
        // The shipped iPhone app subscribes to everything. The notification
        // extension names only `terminal` and reads little before its
        // `push_detail` reply, so a long PR list must not reach it.
        ServerMsg::ChangesDeviceState { .. } => subscribed(topics, Topic::AuthoredPrs),
        ServerMsg::FredState { .. } | ServerMsg::SlackState { .. } => {
            subscribed(topics, Topic::Fred)
        }
        // Agent-authored pane layout broadcasts (Phase 1). `Notification`
        // (W5 — current-pr-collision) reuses this topic rather than adding
        // a new one, deliberately: every client that already renders
        // FocusLayout/PaneContent has already subscribed to it, so an older
        // client can't silently miss a Notification just because it never
        // learned about a topic that postdates it.
        ServerMsg::FocusLayout { .. }
        | ServerMsg::PaneContent { .. }
        | ServerMsg::FocusCreated { .. }
        | ServerMsg::Notification { .. } => subscribed(topics, Topic::Layout),
        ServerMsg::DecisionRequest { .. } | ServerMsg::DecisionResolved { .. } => {
            subscribed(topics, Topic::Decision)
        }
        ServerMsg::ModelCatalog { .. }
        | ServerMsg::ModelDefaults { .. }
        | ServerMsg::SessionModelState(_) => wants_model(topics),
        // What a connection missed on a topic: for those who follow the topic.
        ServerMsg::Gap { topic, .. } => topic_wanted(topics, topic),
        // Terminal metadata, for anyone following terminals (an empty list
        // included). FND-1 keeps it off TCP whatever the topics say.
        ServerMsg::TerminalState { .. } | ServerMsg::TerminalClosed(_) => {
            subscribed(topics, Topic::Terminal)
        }
        // Terminal bytes and per-connection replies are never broadcast: they
        // go to one connection's targeted channel or terminal stream.
        ServerMsg::TerminalOutput { .. }
        | ServerMsg::TerminalReplay { .. }
        | ServerMsg::TerminalRefused { .. }
        | ServerMsg::TerminalRemoteSummary { .. }
        | ServerMsg::TerminalList { .. }
        // A staging list is targeted to connections that declared
        // `terminal_staging_ui`, never broadcast.
        | ServerMsg::TerminalStagingList { .. } => false,
        // Remote shell frames name a production target and the agent's reason:
        // each goes to chosen connections only, never to everyone.
        ServerMsg::RemoteShellTargets { .. }
        | ServerMsg::RemoteShellConfirmRequest { .. }
        | ServerMsg::RemoteShellResolved { .. }
        | ServerMsg::EnvTunnelConfirmRequest { .. }
        | ServerMsg::EnvTunnelResolved { .. }
        | ServerMsg::EnvTunnelOpened { .. }
        | ServerMsg::EnvTunnelRefused { .. }
        | ServerMsg::EnvTunnelList { .. }
        | ServerMsg::EnvPolicyPreview { .. }
        | ServerMsg::EnvPolicyState { .. }
        | ServerMsg::EnvTunnelUnsanctioned { .. } => false,
        // This variant is TUI-internal; the daemon never produces it and should
        // never forward it even if it somehow appears.
        ServerMsg::DaemonReconnected => false,
        // PTY + control messages are always forwarded (handled via targeted channel).
        _ => true,
    }
}

/// The `ActivityHealth` verdict for `mgr`, given whether the ambient-activity
/// hook is installed. Shared by the attach-time replay and by the broadcast
/// the daemon sends when ingestion first begins, so a connected client's
/// footer is corrected without a reconnect (it used to keep saying "install
/// the hook" until the app relaunched).
pub fn activity_health_msg(mgr: &SessionManager, hook_installed: bool) -> ServerMsg {
    let health = mgr.activity_health();
    let reason = if health.ingesting {
        None
    } else if hook_installed {
        Some("activity hook installed but no event has arrived yet".to_string())
    } else {
        Some(
            "activity hook not installed — run `bin/nostromo-doctor --fix` to install it"
                .to_string(),
        )
    };
    ServerMsg::ActivityHealth {
        ingesting: health.ingesting,
        reason,
        last_event_at: health.last_event_at,
        hook_installed,
        replay: None,
    }
}

/// A [`LocalDispatch`] over an empty, in-memory daemon, for the uplink's tests
/// (its fields are private to this module).
#[cfg(test)]
mod local_dispatch_for_tests {
    use super::*;

    impl LocalDispatch {
        pub(in crate::ipc) fn for_test(
            session_mgr: Arc<Mutex<SessionManager>>,
            perri_state_dir: PathBuf,
        ) -> Self {
            Self {
                session_mgr,
                perri_state_dir,
                decisions: Arc::new(Mutex::new(DecisionRegistry::new())),
                held_mother_jobs: Arc::new(Mutex::new(HashSet::new())),
                terminals: TerminalManager::in_memory(),
                broadcast_tx: broadcast::channel(8).0,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn welcome_reports_only_the_enabled_agents() {
        let mut mgr = SessionManager::new();
        match welcome_msg(&mgr, None) {
            ServerMsg::Welcome {
                enabled_agents,
                disabled_agents,
                ..
            } => {
                assert_eq!(
                    enabled_agents,
                    Some(vec![
                        "fred".into(),
                        "huey".into(),
                        "mother".into(),
                        "perri".into(),
                        "teri".into()
                    ])
                );
                assert_eq!(disabled_agents, Some(vec![]), "nothing is off");
            }
            other => panic!("{other:?}"),
        }
        mgr.configure_enabled_agents(crate::agents::EnabledAgents {
            fred: false,
            huey: true,
            perri: true,
            teri: true,
        });
        match welcome_msg(&mgr, None) {
            ServerMsg::Welcome {
                enabled_agents,
                disabled_agents,
                ..
            } => {
                assert_eq!(
                    enabled_agents,
                    Some(vec![
                        "huey".into(),
                        "mother".into(),
                        "perri".into(),
                        "teri".into()
                    ])
                );
                assert_eq!(disabled_agents, Some(vec!["fred".to_string()]));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_refusal_reason_is_short_and_free_of_control_characters() {
        let long = format!("nope\n\x1b[31m{}", "x".repeat(500));
        let reason = bounded_reason(&long);
        assert!(reason.chars().count() <= 120, "{}", reason.chars().count());
        assert!(!reason.chars().any(|c| c.is_control()), "{reason:?}");
        assert!(reason.starts_with("nope"));
    }

    use super::*;
    use crate::ipc::protocol::DecisionChoice;

    // ── uplink admission (the `Hello` deadline reads `was_admitted`) ──────────

    #[test]
    fn an_uplink_is_neither_admitted_nor_was_admitted_before_its_hello() {
        let admission = UplinkAdmission::default();
        assert!(!admission.is_admitted());
        assert!(!admission.was_admitted());
    }

    #[test]
    fn an_admitted_uplink_is_admitted_and_was_admitted() {
        let admission = UplinkAdmission::default();
        admission.admit();
        assert!(admission.is_admitted());
        assert!(admission.was_admitted());
    }

    #[test]
    fn a_released_uplink_is_no_longer_admitted_but_always_was() {
        let admission = UplinkAdmission::default();
        admission.admit();
        admission.release();
        assert!(!admission.is_admitted(), "frames after the release drop");
        assert!(
            admission.was_admitted(),
            "the Hello deadline must never re-arm for a satellite that was admitted"
        );
    }

    #[test]
    fn releasing_an_uplink_that_was_never_admitted_does_not_make_it_admitted() {
        let admission = UplinkAdmission::default();
        admission.release();
        assert!(!admission.is_admitted());
        assert!(!admission.was_admitted());
    }

    // ── slash commands ────────────────────────────────────────────────────────

    #[test]
    fn welcome_advertises_slash_commands_and_the_features_it_already_did() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::with_store_path(dir.path().join("s.json"));
        match welcome_msg(&mgr, None) {
            ServerMsg::Welcome { features, .. } => {
                assert!(
                    features.iter().any(|f| f == "slash_commands_v1"),
                    "{features:?}"
                );
                assert!(
                    features.iter().any(|f| f == "focus_activity_v1"),
                    "{features:?}"
                );
                for advertised in [
                    "tracker_edit_v1",
                    "tracker_conflict_ids_v1",
                    "tracker_ack_dropped_v1",
                    "session_mcp_v1",
                    "device_read_safe_v1",
                ] {
                    assert!(
                        features.iter().any(|f| f == advertised),
                        "{advertised} missing: {features:?}"
                    );
                }
            }
            other => panic!("{other:?}"),
        }
    }

    /// A `session_spawn` frame off the wire, handled as the operator app sends it.
    fn spawn_frame_answers(frame: serde_json::Value) -> Vec<ServerMsg> {
        let msg: ClientMsg = serde_json::from_value(frame).expect("a session_spawn frame decodes");
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
            dir.path().join("s.json"),
        )));
        let (ttx, mut trx) = mpsc::unbounded_channel();
        let (btx, _brx) = broadcast::channel(8);
        handle_client_msg(
            msg,
            PeerTrust::OperatorApp,
            None,
            None,
            &SensitiveTags::in_memory(),
            "conn",
            "client",
            &mgr,
            &ttx,
            &btx,
            dir.path(),
            &Arc::new(Mutex::new(DecisionRegistry::new())),
            &Arc::new(Mutex::new(HashSet::new())),
            None,
            &TerminalManager::in_memory(),
        );
        let mut out = Vec::new();
        while let Ok(m) = trx.try_recv() {
            out.push(m);
        }
        out
    }

    fn decision_with_push_facts() -> ServerMsg {
        ServerMsg::DecisionRequest {
            tag: "t".into(),
            request_id: "r".into(),
            prompt: "p".into(),
            detail: None,
            choices: vec![],
            context_pane_id: None,
            host: None,
            deadline: None,
            agent_class: None,
            operator_presence: Some(crate::push::wire::Presence::Away),
            repo: Some("admin-portal".into()),
            repo_owner: Some("Carefeed".into()),
            devices_may_answer: false,
            stays_on_host: None,
            you_may_answer: false,
        }
    }

    #[test]
    fn you_may_answer_is_stamped_for_a_paired_peer_and_no_other_trust() {
        use crate::ipc::act::decide::DecisionFacts;
        use crate::ipc::devices::DeviceKind;
        let open = Some(DecisionFacts {
            may_answer: true,
            stays_on_host: None,
        });
        let yes = |_: Option<&str>, _: &str| Some((true, true, DeviceKind::Iphone));
        let stamped = |trust, facts| match stamp_you_may_answer(
            decision_with_push_facts(),
            facts,
            trust,
            yes,
        ) {
            ServerMsg::DecisionRequest { you_may_answer, .. } => you_may_answer,
            other => panic!("{other:?}"),
        };
        assert!(stamped(PeerTrust::Paired, open));
        for trust in [
            PeerTrust::Tcp,
            PeerTrust::Routed,
            PeerTrust::OperatorApp,
            PeerTrust::LocalOther,
        ] {
            assert!(!stamped(trust, open), "{trust:?}");
        }
        assert!(!stamped(PeerTrust::Paired, None), "no facts, no stamp");
    }

    #[test]
    fn presence_repo_and_owner_are_stripped_for_every_network_style_peer_and_kept_for_the_rest() {
        let facts = |msg: ServerMsg| match msg {
            ServerMsg::DecisionRequest {
                operator_presence,
                repo,
                repo_owner,
                ..
            } => (
                operator_presence.is_some(),
                repo.is_some(),
                repo_owner.is_some(),
            ),
            other => panic!("{other:?}"),
        };
        for trust in [PeerTrust::Paired, PeerTrust::Tcp, PeerTrust::Routed] {
            assert_eq!(
                facts(without_operator_presence(decision_with_push_facts(), trust)),
                (false, false, false),
                "{trust:?}"
            );
        }
        // A local peer and a satellite's uplink (the primary needs these) keep them.
        for trust in [PeerTrust::OperatorApp, PeerTrust::LocalOther] {
            assert_eq!(
                facts(without_operator_presence(decision_with_push_facts(), trust)),
                (true, true, true),
                "{trust:?}"
            );
        }
    }

    /// The combined presence after `trust` sends `OperatorPresence { away }` on a
    /// connection the registry already counts as an operator app's.
    fn presence_after_away_from(trust: PeerTrust) -> Option<crate::push::wire::Presence> {
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
            dir.path().join("s.json"),
        )));
        let (ttx, _trx) = mpsc::unbounded_channel();
        let (btx, _brx) = broadcast::channel(8);
        let decisions = Arc::new(Mutex::new(DecisionRegistry::new()));
        decisions.lock().unwrap().add_operator("conn");
        handle_client_msg(
            ClientMsg::OperatorPresence {
                state: crate::push::wire::Presence::Away,
            },
            trust,
            None,
            None,
            &SensitiveTags::in_memory(),
            "conn",
            "client",
            &mgr,
            &ttx,
            &btx,
            dir.path(),
            &decisions,
            &Arc::new(Mutex::new(HashSet::new())),
            None,
            &TerminalManager::in_memory(),
        );
        let presence = decisions.lock().unwrap().combined_presence();
        presence
    }

    #[test]
    fn operator_presence_is_honoured_only_from_the_verified_app() {
        use crate::push::wire::Presence;
        assert_eq!(
            presence_after_away_from(PeerTrust::OperatorApp),
            Some(Presence::Away),
            "the verified app's report counts"
        );
        // Any other peer, even on a connection registered as an operator, changes nothing:
        // a spoofed `away` would make the engine push decisions the operator can see.
        for trust in [PeerTrust::LocalOther, PeerTrust::Paired, PeerTrust::Tcp] {
            assert_eq!(presence_after_away_from(trust), None, "{trust:?}");
        }
    }

    #[test]
    fn a_session_spawn_frame_claiming_no_codebase_without_a_folder_is_refused_by_the_daemon() {
        // The focus registry knows nothing of this tag: only the frame's own flag
        // can make the daemon refuse (the app's registry push is debounced).
        let out = spawn_frame_answers(serde_json::json!({
            "type": "session_spawn",
            "tag": "spaces-1",
            "agent_name": "claude",
            "view_name": "Spaces",
            "remote_control": false,
            "no_codebase": true
        }));
        assert!(
            matches!(
                out.as_slice(),
                [ServerMsg::Error { message }] if message.contains("no-codebase focus needs its own folder")
            ),
            "{out:?}"
        );
    }

    fn commands_get_as(trust: PeerTrust, tag: &str) -> Vec<ServerMsg> {
        msg_as(
            trust,
            ClientMsg::SessionCommandsGet {
                request_id: "rq-1".into(),
                tag: tag.into(),
            },
        )
    }

    fn msg_as(trust: PeerTrust, msg: ClientMsg) -> Vec<ServerMsg> {
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
            dir.path().join("s.json"),
        )));
        let (ttx, mut trx) = mpsc::unbounded_channel();
        let (btx, _brx) = broadcast::channel(8);
        handle_client_msg(
            msg,
            trust,
            None,
            None,
            &SensitiveTags::in_memory(),
            "conn",
            "client",
            &mgr,
            &ttx,
            &btx,
            dir.path(),
            &Arc::new(Mutex::new(DecisionRegistry::new())),
            &Arc::new(Mutex::new(HashSet::new())),
            None,
            &TerminalManager::in_memory(),
        );
        let mut out = Vec::new();
        while let Ok(m) = trx.try_recv() {
            out.push(m);
        }
        out
    }

    #[test]
    fn a_local_peer_asking_for_a_tag_with_no_session_is_told_none_and_its_request_id_comes_back() {
        for trust in [PeerTrust::OperatorApp, PeerTrust::LocalOther] {
            let out = commands_get_as(trust, "ghost");
            assert!(
                matches!(
                    out.as_slice(),
                    [ServerMsg::SessionCommands { request_id, tag, source, commands }]
                        if request_id == "rq-1" && tag == "ghost" && source == "none" && commands.is_empty()
                ),
                "{trust:?}: {out:?}"
            );
        }
    }

    #[test]
    fn a_network_peer_asking_for_commands_is_refused_and_told_nothing_of_them() {
        let out = commands_get_as(PeerTrust::Tcp, "ghost");
        assert!(
            !out.iter()
                .any(|m| matches!(m, ServerMsg::SessionCommands { .. })),
            "{out:?}"
        );
        assert!(
            out.iter().any(
                |m| matches!(m, ServerMsg::Error { message } if message.contains("requires_secure_connection"))
            ),
            "{out:?}"
        );
    }

    fn mcp_status_request() -> ClientMsg {
        ClientMsg::SessionMcp {
            request_id: "rq-m".into(),
            tag: "ghost".into(),
            action: crate::ipc::protocol::McpAction::Reconnect,
            server: Some("x".into()),
            enabled: None,
        }
    }

    #[test]
    fn a_peer_that_is_not_the_verified_app_is_refused_the_mcp_verb() {
        use crate::ipc::protocol::McpOutcome;
        for trust in [PeerTrust::LocalOther, PeerTrust::Tcp] {
            let out = msg_as(trust, mcp_status_request());
            assert!(
                matches!(
                    out.as_slice(),
                    [ServerMsg::SessionMcpResult {
                        outcome: McpOutcome::Refused,
                        servers: None,
                        message: Some(_),
                        ..
                    }]
                ),
                "{trust:?}: {out:?}"
            );
        }
    }

    #[test]
    fn the_verified_app_is_told_a_missing_session_is_not_running() {
        use crate::ipc::protocol::McpOutcome;
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
            dir.path().join("s.json"),
        )));
        let (ttx, mut trx) = mpsc::unbounded_channel();
        let (btx, _brx) = broadcast::channel(8);
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        handle_client_msg(
            mcp_status_request(),
            PeerTrust::OperatorApp,
            None,
            None,
            &SensitiveTags::in_memory(),
            "conn",
            "client",
            &mgr,
            &ttx,
            &btx,
            dir.path(),
            &Arc::new(Mutex::new(DecisionRegistry::new())),
            &Arc::new(Mutex::new(HashSet::new())),
            None,
            &TerminalManager::in_memory(),
        );
        let reply = rt.block_on(async { trx.recv().await }).unwrap();
        assert!(
            matches!(
                reply,
                ServerMsg::SessionMcpResult {
                    outcome: McpOutcome::NotRunning,
                    ..
                }
            ),
            "{reply:?}"
        );
    }

    fn perri_action_with(enabled: crate::agents::EnabledAgents, dir: &Path) -> Vec<ServerMsg> {
        let mut mgr = SessionManager::new();
        mgr.configure_enabled_agents(enabled);
        let mgr = Arc::new(Mutex::new(mgr));
        let (ttx, mut trx) = mpsc::unbounded_channel();
        let (btx, _brx) = broadcast::channel(8);
        handle_client_msg(
            ClientMsg::PerriAction {
                action: "load_pr".into(),
                pr_number: Some(7),
                repo: Some("o/r".into()),
                tag: None,
            },
            PeerTrust::OperatorApp,
            None,
            None,
            &SensitiveTags::in_memory(),
            "conn",
            "client",
            &mgr,
            &ttx,
            &btx,
            dir,
            &Arc::new(Mutex::new(DecisionRegistry::new())),
            &Arc::new(Mutex::new(HashSet::new())),
            None,
            &TerminalManager::in_memory(),
        );
        let mut out = Vec::new();
        while let Ok(m) = trx.try_recv() {
            out.push(m);
        }
        out
    }

    #[test]
    fn perri_action_is_refused_without_touching_state_when_perri_is_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let off = crate::agents::EnabledAgents {
            fred: true,
            huey: true,
            perri: false,
            teri: true,
        };
        let out = perri_action_with(off, dir.path());
        assert!(
            matches!(out.as_slice(), [ServerMsg::Error { message }] if message == PERRI_DISABLED),
            "{out:?}"
        );
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            0,
            "no Perri state files written"
        );
    }

    #[tokio::test]
    async fn perri_action_still_runs_when_perri_is_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let out = perri_action_with(crate::agents::EnabledAgents::all(), dir.path());
        assert!(out.is_empty(), "{out:?}");
        // The action runs on a spawned task; wait for its state file.
        for _ in 0..100 {
            if std::fs::read_dir(dir.path()).unwrap().count() > 0 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("enabled Perri's load_pr wrote nothing");
    }

    #[test]
    fn log_safe_strips_newlines_and_bounds_length() {
        let nasty = format!(
            "a\nb\r\nINFO forged line\u{202e}{}",
            "x".repeat(4 * 1024 * 1024)
        );
        let out = log_safe(&nasty);
        assert!(
            !out.contains('\n') && !out.contains('\r') && !out.contains('\u{202e}'),
            "{out:?}"
        );
        assert!(out.len() <= 256, "{}", out.len());
        assert_eq!(log_safe("req-1"), "req-1");
    }

    #[test]
    fn frame_type_names_the_variant_and_never_the_content() {
        let bytes = br#"{"type":"approval_answer","request_id":"SECRET-CONTENT"}"#;
        assert_eq!(frame_type(bytes), "approval_answer");
        assert_eq!(frame_type(b"not json SECRET"), "unreadable");
        assert_eq!(frame_type(b"{\"type\":\"a\\nb\"}"), "a b");
    }

    fn sample_decision_request() -> ServerMsg {
        ServerMsg::DecisionRequest {
            tag: "mother".into(),
            request_id: "req-1".into(),
            prompt: "Ship it?".into(),
            detail: None,
            choices: vec![
                DecisionChoice {
                    id: "approve".into(),
                    label: "Approve".into(),
                    detail: None,
                    is_default: false,
                },
                DecisionChoice {
                    id: "reject".into(),
                    label: "Reject".into(),
                    detail: None,
                    is_default: false,
                },
            ],
            context_pane_id: None,
            host: None,
            deadline: None,
            agent_class: None,
            operator_presence: None,
            repo: None,
            repo_owner: None,
            devices_may_answer: false,
            stays_on_host: None,
            you_may_answer: false,
        }
    }

    #[test]
    fn decision_request_matches_when_subscribed_to_the_decision_topic() {
        assert!(message_matches_topics(
            &sample_decision_request(),
            &[Topic::Decision]
        ));
    }

    #[test]
    fn decision_request_does_not_match_a_subscription_to_some_other_topic() {
        assert!(!message_matches_topics(
            &sample_decision_request(),
            &[Topic::Activity]
        ));
    }

    #[test]
    fn decision_request_matches_an_empty_topic_list_meaning_everything() {
        assert!(message_matches_topics(&sample_decision_request(), &[]));
    }

    // ── DecisionResolved routes under Topic::Decision too (multi-window fix) ──
    //
    // Every window's sheet needs to learn a request resolved, not just the
    // window whose sheet the operator actually used — that propagation rides
    // the same Topic::Decision gate as the original DecisionRequest.

    fn sample_decision_resolved() -> ServerMsg {
        ServerMsg::DecisionResolved {
            tag: "mother".into(),
            request_id: "req-1".into(),
            resolution: crate::ipc::protocol::DecisionResolution::Answered,
            choice_id: Some("approve".into()),
            host: None,
            by_device: None,
        }
    }

    #[test]
    fn decision_resolved_matches_when_subscribed_to_the_decision_topic() {
        assert!(message_matches_topics(
            &sample_decision_resolved(),
            &[Topic::Decision]
        ));
    }

    #[test]
    fn decision_resolved_does_not_match_a_subscription_to_some_other_topic() {
        assert!(!message_matches_topics(
            &sample_decision_resolved(),
            &[Topic::Activity]
        ));
    }

    #[test]
    fn decision_resolved_matches_an_empty_topic_list_meaning_everything() {
        assert!(message_matches_topics(&sample_decision_resolved(), &[]));
    }

    // ── ServerMsg::Notification routes under Topic::Layout (W5 —
    // current-pr-collision) ───────────────────────────────────────────────────
    //
    // Reuses the existing topic the macOS client already subscribes to for
    // pane-layout traffic — no new `Topic` variant, no client-side
    // subscribe-list change needed. No production caller sends a
    // `Notification` yet (that lands a wedge later), so this is proven
    // directly: the pure predicate, and — because nothing else exercises this
    // path — the real `tokio::sync::broadcast` transport end to end.

    fn sample_notification() -> ServerMsg {
        ServerMsg::Notification {
            tag: "perri".into(),
            level: crate::ipc::protocol::NotificationLevel::Warning,
            message: "test".into(),
        }
    }

    #[test]
    fn notification_matches_when_subscribed_to_the_layout_topic() {
        assert!(message_matches_topics(
            &sample_notification(),
            &[Topic::Layout]
        ));
    }

    #[test]
    fn notification_does_not_match_a_subscription_to_some_other_topic() {
        assert!(!message_matches_topics(
            &sample_notification(),
            &[Topic::Activity]
        ));
    }

    #[test]
    fn notification_matches_an_empty_topic_list_meaning_everything() {
        assert!(message_matches_topics(&sample_notification(), &[]));
    }

    #[tokio::test]
    async fn a_notification_sent_through_a_real_broadcast_channel_still_carries_its_tag_and_topic_gate(
    ) {
        // Proves the actual `tokio::sync::broadcast` plumbing carries the
        // variant intact end to end — not just the pure predicate above —
        // since no real trigger calls this path for at least one more wedge
        // and it must still be demonstrably wired correctly today.
        let (tx, mut rx) = broadcast::channel::<ServerMsg>(8);
        tx.send(sample_notification())
            .expect("send into a fresh channel");

        let received = rx.recv().await.expect("receive back out");

        assert!(message_matches_topics(&received, &[Topic::Layout]));
        assert!(!message_matches_topics(&received, &[Topic::Activity]));
        match received {
            ServerMsg::Notification { tag, .. } => assert_eq!(tag, "perri"),
            other => panic!("expected Notification, got {other:?}"),
        }
    }

    // ── ambient activity routes under Topic::Activity ─────────────────────────

    #[test]
    fn activity_snapshot_and_health_route_under_topic_activity() {
        let snapshot = ServerMsg::ActivitySnapshot {
            tag: "cody-1".into(),
            streams: Vec::<ActivityStreamWire>::new(),
        };
        let health = ServerMsg::ActivityHealth {
            ingesting: true,
            reason: None,
            last_event_at: None,
            hook_installed: true,
            replay: None,
        };

        assert!(message_matches_topics(&snapshot, &[Topic::Activity]));
        assert!(message_matches_topics(&health, &[Topic::Activity]));

        // A subscription to an unrelated topic must not see either message
        // (empty `topics` is the "no filter" wildcard, so use a concrete,
        // different topic here).
        assert!(!message_matches_topics(&snapshot, &[Topic::Fred]));
        assert!(!message_matches_topics(&health, &[Topic::Fred]));
    }

    #[test]
    fn the_health_message_flips_from_a_reason_to_none_once_an_event_is_ingested() {
        let mut mgr = SessionManager::with_store_path(
            std::env::temp_dir().join(format!("nostromo-health-{}.json", std::process::id())),
        );
        match activity_health_msg(&mgr, false) {
            ServerMsg::ActivityHealth {
                ingesting,
                reason,
                hook_installed,
                ..
            } => {
                assert!(!ingesting);
                assert!(!hook_installed);
                assert!(reason.unwrap().contains("bin/nostromo-doctor --fix"));
            }
            other => panic!("expected ActivityHealth, got {other:?}"),
        }

        mgr.ingest_activity_event(crate::agent_bus::ActivityEvent {
            ts: chrono::Utc::now(),
            agent: "Bash".into(),
            kind: "tool_use".into(),
            summary: "ls".into(),
            focus_tag: Some("fred".into()),
            session_id: None,
            agent_type: None,
            tool_name: Some("Bash".into()),
            tool_use_id: None,
            cwd: None,
            agent_id: None,
            parent_agent_id: None,
            seq: None,
            host: None,
        });

        match activity_health_msg(&mgr, true) {
            ServerMsg::ActivityHealth {
                ingesting,
                reason,
                last_event_at,
                ..
            } => {
                assert!(ingesting);
                assert!(reason.is_none(), "a healthy ingest must clear the reason that told the operator to install the hook");
                assert!(last_event_at.is_some());
            }
            other => panic!("expected ActivityHealth, got {other:?}"),
        }
    }

    // ── model topic: only clients that name it get model frames and notes ──

    fn note_block() -> crate::ipc::stream_json::TurnBlock {
        crate::ipc::stream_json::TurnBlock::Note {
            note_kind: crate::model::notes::NoteKind::ModelChanged,
            text: "Model changed to Opus (from Sonnet) by you.".into(),
            ts: chrono::Utc::now(),
            visual: None,
        }
    }

    fn turn_with_note() -> crate::ipc::stream_json::Turn {
        crate::ipc::stream_json::Turn {
            id: "t0".into(),
            user_input: "hi".into(),
            timestamp: None,
            blocks: vec![
                note_block(),
                crate::ipc::stream_json::TurnBlock::text("hello"),
            ],
            is_complete: true,
            user_parts: Vec::new(),
            sent_from: None,
            origin: None,
            image_count: 0,
        }
    }

    #[test]
    fn model_frames_go_only_to_clients_that_name_the_model_topic() {
        let catalog = ServerMsg::ModelCatalog {
            families: vec![],
            stale: false,
            fetched_at: None,
            newer: vec![],
        };
        assert!(message_matches_topics(&catalog, &[Topic::Model]));
        assert!(
            !message_matches_topics(&catalog, &[]),
            "the everything-list predates model frames"
        );
        assert!(!message_matches_topics(&catalog, &[Topic::Activity]));
    }

    #[test]
    fn a_client_that_has_not_asked_for_model_frames_gets_transcripts_without_notes() {
        let turns = ServerMsg::SessionTurns {
            tag: "cody-1".into(),
            turns: vec![turn_with_note()],
            host: None,
        };
        match without_notes_unless_model(turns.clone(), &[Topic::Activity], PeerTrust::OperatorApp)
        {
            Some(ServerMsg::SessionTurns { turns, .. }) => {
                assert_eq!(
                    turns[0].blocks,
                    vec![crate::ipc::stream_json::TurnBlock::text("hello")]
                );
            }
            other => panic!("{other:?}"),
        }
        let note = ServerMsg::SessionTurnDelta {
            tag: "cody-1".into(),
            delta: crate::ipc::stream_json::TurnDelta::Note {
                turn_id: Some("t0".into()),
                block: note_block(),
            },
            host: None,
        };
        assert!(without_notes_unless_model(note.clone(), &[], PeerTrust::OperatorApp).is_none());
        // A client that names the topic gets both untouched.
        assert!(
            without_notes_unless_model(note, &[Topic::Model], PeerTrust::OperatorApp).is_some()
        );
        match without_notes_unless_model(turns, &[Topic::Model], PeerTrust::OperatorApp) {
            Some(ServerMsg::SessionTurns { turns, .. }) => assert_eq!(turns[0].blocks.len(), 2),
            other => panic!("{other:?}"),
        }
    }

    fn visual_note_block() -> crate::ipc::stream_json::TurnBlock {
        crate::ipc::stream_json::TurnBlock::Note {
            note_kind: crate::model::notes::NoteKind::Visual,
            text: "Picture shown to devices: Sheet".into(),
            ts: chrono::Utc::now(),
            visual: None,
        }
    }

    #[test]
    fn the_visual_note_reaches_every_client_whatever_topics_it_named() {
        use crate::ipc::stream_json::{Turn, TurnDelta};
        let turns = ServerMsg::SessionTurns {
            tag: "cody-1".into(),
            turns: vec![Turn {
                blocks: vec![note_block(), visual_note_block()],
                ..turn_with_note()
            }],
            host: None,
        };
        let started = ServerMsg::SessionTurnDelta {
            tag: "cody-1".into(),
            delta: TurnDelta::TurnStarted {
                turn: Turn {
                    blocks: vec![note_block(), visual_note_block()],
                    ..turn_with_note()
                },
            },
            host: None,
        };
        let appended = ServerMsg::SessionTurnDelta {
            tag: "cody-1".into(),
            delta: TurnDelta::BlockAppended {
                turn_id: "t0".into(),
                block: visual_note_block(),
            },
            host: None,
        };
        let noted = ServerMsg::SessionTurnDelta {
            tag: "cody-1".into(),
            delta: TurnDelta::Note {
                turn_id: Some("t0".into()),
                block: visual_note_block(),
            },
            host: None,
        };
        let has = |blocks: &[crate::ipc::stream_json::TurnBlock],
                   kind: crate::model::notes::NoteKind| {
            blocks.iter().any(|b| {
                matches!(b, crate::ipc::stream_json::TurnBlock::Note { note_kind, .. } if *note_kind == kind)
            })
        };
        use crate::model::notes::NoteKind;
        let topic_sets: [&[Topic]; 4] =
            [&[], &[Topic::Activity], &[Topic::Model], &[Topic::Devices]];
        for trust in [PeerTrust::OperatorApp, PeerTrust::Paired, PeerTrust::Tcp] {
            for topics in topic_sets {
                match without_notes_unless_model(turns.clone(), topics, trust) {
                    Some(ServerMsg::SessionTurns { turns, .. }) => {
                        assert!(
                            has(&turns[0].blocks, NoteKind::Visual),
                            "{trust:?} {topics:?}"
                        );
                        // The model note is still the Model topic's alone.
                        assert_eq!(
                            has(&turns[0].blocks, NoteKind::ModelChanged),
                            wants_model(topics),
                            "{trust:?} {topics:?}"
                        );
                    }
                    other => panic!("{other:?}"),
                }
                match without_notes_unless_model(started.clone(), topics, trust) {
                    Some(ServerMsg::SessionTurnDelta {
                        delta: TurnDelta::TurnStarted { turn },
                        ..
                    }) => assert!(has(&turn.blocks, NoteKind::Visual)),
                    other => panic!("{other:?}"),
                }
                assert!(without_notes_unless_model(appended.clone(), topics, trust).is_some());
                assert!(without_notes_unless_model(noted.clone(), topics, trust).is_some());
            }
        }
    }

    fn moved_here_block() -> crate::ipc::stream_json::TurnBlock {
        crate::ipc::stream_json::TurnBlock::Note {
            note_kind: crate::model::notes::NoteKind::MovedHere,
            text: "This conversation ran in /work/gone, which no longer exists.".into(),
            ts: chrono::Utc::now(),
            visual: None,
        }
    }

    #[test]
    fn a_network_peer_subscribed_to_model_never_gets_the_moved_here_note() {
        use crate::ipc::stream_json::{Turn, TurnDelta};
        let other_note = note_block();
        let turns = ServerMsg::SessionTurns {
            tag: "cody-1".into(),
            turns: vec![Turn {
                blocks: vec![moved_here_block(), other_note.clone()],
                ..turn_with_note()
            }],
            host: None,
        };
        let delta = ServerMsg::SessionTurnDelta {
            tag: "cody-1".into(),
            delta: TurnDelta::Note {
                turn_id: Some("t0".into()),
                block: moved_here_block(),
            },
            host: None,
        };
        let started = ServerMsg::SessionTurnDelta {
            tag: "cody-1".into(),
            delta: TurnDelta::TurnStarted {
                turn: Turn {
                    blocks: vec![moved_here_block()],
                    ..turn_with_note()
                },
            },
            host: None,
        };
        let model = [Topic::Model];
        // The network peer keeps the other notes, and loses only this one.
        match without_notes_unless_model(turns.clone(), &model, PeerTrust::Tcp) {
            Some(ServerMsg::SessionTurns { turns, .. }) => {
                assert_eq!(turns[0].blocks, vec![other_note])
            }
            other => panic!("{other:?}"),
        }
        assert!(without_notes_unless_model(delta.clone(), &model, PeerTrust::Tcp).is_none());
        match without_notes_unless_model(started.clone(), &model, PeerTrust::Tcp) {
            Some(ServerMsg::SessionTurnDelta {
                delta: TurnDelta::TurnStarted { turn },
                ..
            }) => assert!(turn.blocks.is_empty()),
            other => panic!("{other:?}"),
        }
        // A local client that asked for model frames still gets it.
        assert!(without_notes_unless_model(delta, &model, PeerTrust::OperatorApp).is_some());
        match without_notes_unless_model(turns, &model, PeerTrust::OperatorApp) {
            Some(ServerMsg::SessionTurns { turns, .. }) => assert_eq!(turns[0].blocks.len(), 2),
            other => panic!("{other:?}"),
        }
    }

    // ── background tasks ────────────────────────────────────────────────────

    fn tasks_frame() -> ServerMsg {
        ServerMsg::SessionTasks {
            tag: "cody-1".into(),
            session_id: Some("sess".into()),
            daemon_epoch: "epoch".into(),
            stop_supported: None,
            tasks: vec![],
        }
    }

    fn task_detail_frame() -> ServerMsg {
        ServerMsg::SessionTaskDetail {
            tag: "cody-1".into(),
            task_id: "t1".into(),
            preview: Some("line".into()),
            progress_summary: None,
            completion_summary: None,
            prompt: None,
        }
    }

    #[test]
    fn the_task_frames_reach_a_client_whatever_topics_it_named() {
        // Like the other session frames, they are not behind a topic: a client
        // attached to the session gets them, and an old client ignores the type.
        for topics in [
            vec![],
            vec![Topic::Activity],
            vec![Topic::Model],
            vec![Topic::Work, Topic::Fred],
            vec![Topic::Layout, Topic::Focuses],
        ] {
            assert!(
                message_matches_topics(&tasks_frame(), &topics),
                "{topics:?}"
            );
            assert!(
                message_matches_topics(&task_detail_frame(), &topics),
                "{topics:?}"
            );
        }
    }

    #[test]
    fn the_tasks_capability_is_advertised_under_its_documented_name() {
        // `Welcome.features` carries this string; the Swift clients look for it.
        assert_eq!(FEATURE_TASKS, "tasks");
    }
}

#[cfg(test)]
mod authored_prs_tests {
    //! The server's side of the author's PR list: the capability in the
    //! Welcome, and which subscriptions are sent the frame.

    use super::*;
    use crate::data::authored_prs::snapshot::*;
    use crate::data::authored_prs::DemandBoard;

    fn snapshot_frame() -> ServerMsg {
        let counts = UsageCounts::default();
        ServerMsg::AuthoredPrs {
            snapshot: AuthoredPrsSnapshot {
                generated_at: chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap(),
                token: TokenState::Connected,
                relay: RelayInfo {
                    state: RelayState::Live,
                    since: None,
                    org: "Carefeed".into(),
                },
                poll: PollInfo {
                    state: PollState::Ok,
                    checked_at: None,
                    interval_secs: 60,
                    resumes_at: None,
                    retry_at: None,
                },
                refresh_blocked: None,
                hidden_orgs: vec![],
                total_open: 0,
                shown: 0,
                prs: vec![],
                usage: UsageView {
                    window_secs: 3600,
                    window: counts,
                    since_start: counts,
                },
            },
        }
    }

    fn features_of(mgr: &SessionManager) -> Vec<String> {
        match welcome_msg(mgr, None) {
            ServerMsg::Welcome { features, .. } => features,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_welcome_lists_authored_prs_v1_only_once_the_feature_is_configured() {
        let tmp = tempfile::tempdir().unwrap();
        let mut mgr = SessionManager::with_store_path(tmp.path().join("sessions.json"));
        let before = features_of(&mgr);
        assert!(
            !before.iter().any(|f| f == FEATURE_AUTHORED_PRS),
            "{before:?}"
        );

        let (board, _inputs) = DemandBoard::new();
        mgr.configure_authored_prs(board);
        let after = features_of(&mgr);
        assert!(after.iter().any(|f| f == "authored_prs_v1"), "{after:?}");
        // The rows carry Perri's verdict whenever the list is on; the hand-off
        // verbs and the merge verb are not on until the actions are configured.
        assert!(
            after.iter().any(|f| f == "authored_prs_perri_v1"),
            "{after:?}"
        );
        assert!(
            !after.iter().any(|f| f == "authored_prs_merge_v1"),
            "{after:?}"
        );
        // Everything advertised before is still advertised.
        for f in &before {
            assert!(after.contains(f), "{f} went missing");
        }
        assert!(
            after.iter().any(|f| f == "authored_prs_conflicts_v1"),
            "{after:?}"
        );
        // The list itself, Perri's verdict and the conflicts fields.
        assert_eq!(after.len(), before.len() + 3);
    }

    #[test]
    fn the_frame_goes_only_to_a_subscription_that_names_the_topic() {
        let frame = snapshot_frame();
        assert!(
            !message_matches_topics(&frame, &[]),
            "the empty everything-list does not include it (an older client cannot decode it)"
        );
        assert!(message_matches_topics(&frame, &[Topic::AuthoredPrs]));
        assert!(message_matches_topics(
            &frame,
            &[Topic::Perri, Topic::AuthoredPrs]
        ));
        assert!(!message_matches_topics(&frame, &[Topic::Perri]));
        assert!(
            !message_matches_topics(&frame, &[Topic::Unknown]),
            "an unknown topic is not it"
        );
        assert!(!message_matches_topics(
            &frame,
            &[Topic::Terminal, Topic::Model]
        ));
    }

    #[test]
    fn the_latest_frame_is_the_one_kept_for_a_late_subscriber() {
        assert_eq!(
            retain_key(&snapshot_frame()).as_deref(),
            Some("authored_prs")
        );
    }

    // ── who may say what is being looked at, and who is sent the list ─────

    /// Dispatch `msgs` in order as a connection of `trust`; what the demand
    /// board ended up with, how many refreshes reached it, and what was
    /// replied. Called straight, so nothing is racing: when this returns every
    /// message has been fully handled.
    fn authored_verbs_as(
        trust: PeerTrust,
        msgs: Vec<ClientMsg>,
    ) -> (crate::data::authored_prs::Demand, usize, Vec<ServerMsg>) {
        let dir = tempfile::tempdir().unwrap();
        let mut mgr = SessionManager::with_store_path(dir.path().join("s.json"));
        let (board, mut inputs) = DemandBoard::new();
        mgr.configure_authored_prs(Arc::clone(&board));
        let mgr = Arc::new(Mutex::new(mgr));
        let (ttx, mut trx) = mpsc::unbounded_channel();
        let (btx, _brx) = broadcast::channel(8);
        for msg in msgs {
            handle_client_msg(
                msg,
                trust,
                None,
                None,
                &SensitiveTags::in_memory(),
                "conn",
                "client",
                &mgr,
                &ttx,
                &btx,
                dir.path(),
                &Arc::new(Mutex::new(DecisionRegistry::new())),
                &Arc::new(Mutex::new(HashSet::new())),
                None,
                &TerminalManager::in_memory(),
            );
        }
        let mut refreshes = 0;
        while inputs.refresh_rx.try_recv().is_ok() {
            refreshes += 1;
        }
        let demand = *inputs.demand_rx.borrow();
        let mut out = Vec::new();
        while let Ok(m) = trx.try_recv() {
            out.push(m);
        }
        (demand, refreshes, out)
    }

    fn demand_msg(level: &str) -> ClientMsg {
        ClientMsg::AuthoredPrsDemand {
            level: level.into(),
        }
    }

    #[test]
    fn the_operator_app_sets_the_demand_and_asks_for_a_refresh() {
        use crate::data::authored_prs::Demand;
        let (demand, refreshes, out) = authored_verbs_as(
            PeerTrust::OperatorApp,
            vec![demand_msg("visible"), ClientMsg::AuthoredPrsRefresh {}],
        );
        assert_eq!(demand, Demand::Visible);
        assert_eq!(refreshes, 1);
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn a_local_client_that_is_not_the_operator_app_can_neither_set_the_demand_nor_ask_for_a_refresh(
    ) {
        use crate::data::authored_prs::Demand;
        // Each verb on its own, so one being refused cannot hide the other
        // getting through.
        let (demand, refreshes, _) =
            authored_verbs_as(PeerTrust::LocalOther, vec![demand_msg("visible")]);
        assert_eq!(demand, Demand::Idle, "the demand verb was acted on");
        assert_eq!(refreshes, 0);

        let (demand, refreshes, _) = authored_verbs_as(
            PeerTrust::LocalOther,
            vec![ClientMsg::AuthoredPrsRefresh {}],
        );
        assert_eq!(demand, Demand::Idle);
        assert_eq!(refreshes, 0, "the refresh verb was acted on");

        // Many of them, in any order, still change nothing.
        let (demand, refreshes, _) = authored_verbs_as(
            PeerTrust::LocalOther,
            vec![
                ClientMsg::AuthoredPrsRefresh {},
                demand_msg("hidden"),
                demand_msg("visible"),
                ClientMsg::AuthoredPrsRefresh {},
            ],
        );
        assert_eq!((demand, refreshes), (Demand::Idle, 0));
    }

    #[test]
    fn a_network_peer_can_neither_set_the_demand_nor_ask_for_a_refresh() {
        use crate::data::authored_prs::Demand;
        let (demand, refreshes, out) = authored_verbs_as(
            PeerTrust::Tcp,
            vec![demand_msg("visible"), ClientMsg::AuthoredPrsRefresh {}],
        );
        assert_eq!((demand, refreshes), (Demand::Idle, 0));
        assert_eq!(
            out.iter()
                .filter(|m| matches!(m, ServerMsg::Error { .. }))
                .count(),
            2,
            "each is refused out loud: {out:?}"
        );
    }

    #[test]
    fn only_the_operator_app_is_subscribed_to_the_authored_prs_topic() {
        let asked = || vec![Topic::Perri, Topic::AuthoredPrs, Topic::Model];
        assert_eq!(
            deliverable_topics(asked(), PeerTrust::OperatorApp),
            asked(),
            "the app keeps every topic it asked for"
        );
        for trust in [PeerTrust::LocalOther, PeerTrust::Tcp] {
            assert_eq!(
                deliverable_topics(asked(), trust),
                vec![Topic::Perri, Topic::Model],
                "{trust:?}: everything but the author's PR list"
            );
            assert!(
                deliverable_topics(vec![Topic::AuthoredPrs], trust).is_empty(),
                "{trust:?}"
            );
            assert!(deliverable_topics(vec![], trust).is_empty());
        }
    }

    #[test]
    fn a_satellite_is_subscribed_to_the_device_list_only_whatever_it_asked_for() {
        use crate::ipc::devices::SatelliteAdmin;
        use crate::ipc::protocol::HostUnavailableReason;

        for admin in [
            SatelliteAdmin::Full,
            SatelliteAdmin::RevokeOnly,
            SatelliteAdmin::ReadOnly,
            SatelliteAdmin::Off,
        ] {
            let trust = PeerTrust::Satellite { admin };
            for asked in [
                vec![],
                vec![Topic::MotherJobs, Topic::Devices],
                vec![Topic::MotherJobs, Topic::Perri, Topic::Focuses],
                vec![Topic::Devices],
            ] {
                assert_eq!(
                    deliverable_topics(asked.clone(), trust),
                    vec![Topic::Devices],
                    "{admin:?} asked for {asked:?}: never empty (that means everything)"
                );
            }
        }

        // Any other network peer still loses the device list.
        for trust in [PeerTrust::Paired, PeerTrust::Tcp] {
            assert_eq!(
                deliverable_topics(vec![Topic::Perri, Topic::Devices], trust),
                vec![Topic::Perri],
                "{trust:?}"
            );
        }

        // Satellite control frames are targeted, never matched by topic; the
        // host list goes to every subscriber.
        let level = ServerMsg::DeviceAdminLevel {
            level: SatelliteAdmin::Full,
            pair_from: vec![],
        };
        let unavailable = ServerMsg::HostUnavailable {
            host: "kobe".into(),
            reason: HostUnavailableReason::Busy,
        };
        let hosts = ServerMsg::Hosts { hosts: vec![] };
        for topics in [
            vec![],
            vec![Topic::Devices],
            vec![Topic::MotherJobs, Topic::Devices],
        ] {
            assert!(!message_matches_topics(&level, &topics), "{topics:?}");
            assert!(!message_matches_topics(&unavailable, &topics), "{topics:?}");
            assert!(message_matches_topics(&hosts, &topics), "{topics:?}");
        }
    }
}

#[cfg(test)]
mod satellite_retention_tests {
    //! What the retained cache keeps of the frames a satellite published, and
    //! what it forgets when the satellite goes.

    use super::*;
    use crate::ipc::stream_json::SessionState;

    fn jobs(host: &str) -> ServerMsg {
        ServerMsg::MotherJobs {
            jobs: vec![],
            host: Some(host.to_string()),
        }
    }

    fn session(host: &str, tag: &str, state: SessionState) -> ServerMsg {
        ServerMsg::SessionState {
            tag: tag.to_string(),
            state,
            host: Some(host.to_string()),
        }
    }

    fn keys_of(cache: &BTreeMap<String, ServerMsg>, host: &str) -> usize {
        let prefix = format!("host:{host}:");
        cache.keys().filter(|k| k.starts_with(&prefix)).count()
    }

    #[test]
    fn purging_a_host_forgets_its_frames_and_only_its_frames() {
        let mut cache = BTreeMap::new();
        apply_retention(&mut cache, jobs("kobe"));
        apply_retention(&mut cache, session("kobe", "cody-1", SessionState::Idle));
        apply_retention(&mut cache, session("kobe", "cody-2", SessionState::Idle));
        apply_retention(&mut cache, jobs("kobe2"));
        apply_retention(&mut cache, ServerMsg::Hosts { hosts: vec![] });
        assert_eq!(keys_of(&cache, "kobe"), 3);
        let retained: RetainedCache = Arc::new(Mutex::new(cache));

        purge_host_retained(&retained, "kobe", false);

        let cache = retained.lock().unwrap();
        assert_eq!(keys_of(&cache, "kobe"), 0, "{:?}", cache.keys());
        assert_eq!(
            keys_of(&cache, "kobe2"),
            1,
            "a host whose name starts with the purged one's is left alone"
        );
        assert!(cache.contains_key("hosts"), "the daemon's own frames stay");
        drop(cache);

        purge_host_retained(&retained, "never-connected", false);
        assert_eq!(retained.lock().unwrap().len(), 2, "nothing else went");
    }

    fn registry(host: &str, tags: &[&str]) -> ServerMsg {
        ServerMsg::FocusRegistryUpdated {
            focuses: tags
                .iter()
                .map(|t| {
                    serde_json::from_value(serde_json::json!({
                        "tag": t, "display_name": "d", "agent_name": "cody", "is_built_in": false,
                    }))
                    .unwrap()
                })
                .collect(),
            host: Some(host.to_string()),
        }
    }

    #[test]
    fn a_registry_that_no_longer_lists_a_tag_drops_its_retained_frames_and_keeps_the_built_ins() {
        let mut cache = BTreeMap::new();
        apply_retention(&mut cache, session("kobe", "cody-1", SessionState::Idle));
        apply_retention(&mut cache, session("kobe", "cody-2", SessionState::Idle));
        apply_retention(&mut cache, session("other", "cody-1", SessionState::Idle));
        apply_retention(
            &mut cache,
            ServerMsg::PerriState {
                tag: "perri".into(),
                queue: vec![],
                current: None,
                jira_site: None,
                host: Some("kobe".into()),
                queue_unfetched: false,
                queue_stale: false,
                queue_hidden: vec![],
                curation: None,
            },
        );
        apply_retention(&mut cache, jobs("kobe"));
        // cody-1 is kept on the Mac: published under an opaque id from now on.
        apply_retention(
            &mut cache,
            registry("kobe", &["focus-0123456789abcdef", "cody-2"]),
        );
        let tags: Vec<String> = cache
            .values()
            .filter_map(|m| match m {
                ServerMsg::SessionState { tag, host, .. } if host.as_deref() == Some("kobe") => {
                    Some(tag.clone())
                }
                _ => None,
            })
            .collect();
        assert_eq!(tags, ["cody-2"], "{:?}", cache.keys());
        assert!(
            cache.contains_key("host:kobe:perri:perri"),
            "the Perri tab's state is not a session"
        );
        assert!(cache.contains_key("host:kobe:mother_jobs:"));
        assert!(
            cache.contains_key("host:other:session_state:cody-1"),
            "another host's frames are left alone"
        );
    }

    #[test]
    fn a_host_keeps_at_most_512_retained_frames_and_a_new_key_past_that_is_not_kept() {
        let mut cache = BTreeMap::new();
        for i in 0..512 {
            apply_retention(
                &mut cache,
                session("kobe", &format!("cody-{i}"), SessionState::Idle),
            );
        }
        assert_eq!(keys_of(&cache, "kobe"), 512);

        // A 513th distinct focus is not kept.
        apply_retention(&mut cache, session("kobe", "cody-512", SessionState::Idle));
        assert_eq!(keys_of(&cache, "kobe"), 512);
        assert!(
            !cache
                .values()
                .any(|m| matches!(m, ServerMsg::SessionState { tag, .. } if tag == "cody-512")),
            "the 513th key was kept"
        );

        // A key already held is still replaced by its newer frame.
        apply_retention(&mut cache, session("kobe", "cody-0", SessionState::MidTurn));
        assert_eq!(keys_of(&cache, "kobe"), 512);
        let newest = cache.values().find_map(|m| match m {
            ServerMsg::SessionState { tag, state, .. } if tag == "cody-0" => Some(*state),
            _ => None,
        });
        assert_eq!(newest, Some(SessionState::MidTurn));

        // Another host's frames, one whose name starts with this one's
        // included, are counted on their own.
        apply_retention(&mut cache, session("sendai", "cody-0", SessionState::Idle));
        apply_retention(&mut cache, session("kobe2", "cody-0", SessionState::Idle));
        apply_retention(&mut cache, jobs("sendai"));
        assert_eq!(keys_of(&cache, "sendai"), 2);
        assert_eq!(keys_of(&cache, "kobe2"), 1);
        assert_eq!(keys_of(&cache, "kobe"), 512);
    }
}

#[cfg(test)]
mod approval_zero_tests {
    //! A retained approvals count that is removed without its source saying so
    //! is announced as `0`; the cap never drops a held approval.

    use super::*;
    use crate::ipc::stream_json::SessionState;

    fn approvals(host: &str, tag: &str, count: u32) -> ServerMsg {
        ServerMsg::ApprovalPending {
            tag: tag.to_string(),
            count,
            host: Some(host.to_string()),
            devices_may_answer: false,
            agent_class: None,
            repo: None,
            repo_owner: None,
        }
    }

    fn session(host: &str, tag: &str) -> ServerMsg {
        ServerMsg::SessionState {
            tag: tag.to_string(),
            state: SessionState::Idle,
            host: Some(host.to_string()),
        }
    }

    fn registry(host: &str, tags: &[&str]) -> ServerMsg {
        ServerMsg::FocusRegistryUpdated {
            focuses: tags
                .iter()
                .map(|t| {
                    serde_json::from_value(serde_json::json!({
                        "tag": t, "display_name": "d", "agent_name": "cody", "is_built_in": false,
                    }))
                    .unwrap()
                })
                .collect(),
            host: Some(host.to_string()),
        }
    }

    fn jobs(host: &str) -> ServerMsg {
        ServerMsg::MotherJobs {
            jobs: vec![],
            host: Some(host.to_string()),
        }
    }

    fn zero_of(host: &str, tag: &str) -> (String, String) {
        (host.to_string(), tag.to_string())
    }

    #[test]
    fn purging_a_host_removes_its_counts_and_announces_nothing() {
        let mut cache = BTreeMap::new();
        apply_retention(&mut cache, approvals("kobe", "cody-1", 1));
        apply_retention(&mut cache, approvals("other", "cody-3", 2));
        let retained: RetainedCache = Arc::new(Mutex::new(cache));

        purge_host_retained(&retained, "kobe", false);

        let cache = retained.lock().unwrap();
        assert_eq!(
            cache.keys().collect::<Vec<_>>(),
            ["host:other:approvals:cody-3"]
        );
    }

    /// The real link-drop purge, with the broadcast channel feeding a real push
    /// engine as in the daemon: a short drop sends nothing and withdraws nothing.
    #[tokio::test]
    async fn a_link_drop_purge_sends_the_push_engine_nothing() {
        use crate::ipc::peer::PeerTrust;
        use crate::push::wire::{HostClass, PushCapabilities, PushEnvironment};
        use crate::push::{ApprovalEligibility, ConfigSource, PushEngine, APPROVAL_SEED_WINDOW};

        struct Anyone;
        impl ApprovalEligibility for Anyone {
            fn may_answer(&self, _: &str, _: &str) -> bool {
                true
            }
            fn session_shared(&self, _: &str, _: &str) -> bool {
                true
            }
            fn host_settled(&self, _: &str) -> bool {
                true
            }
            fn attached_with_cards(&self, _: &str, _: &str, _: &str) -> bool {
                false
            }
        }

        let relay = Arc::new(crate::push::transport::RecordingTransport::new());
        let tmp = tempfile::TempDir::new().unwrap();
        let mut cfg = crate::config::PushConfig {
            state_dir: Some(tmp.path().join("push")),
            ..Default::default()
        };
        cfg.hosts.insert("sendai".into(), HostClass::Personal);
        let source: ConfigSource = Arc::new(move || cfg.clone());
        let engine = PushEngine::with_sender(
            source,
            "tokyo".into(),
            None,
            relay.clone(),
            crate::push::SenderInfo::default(),
        )
        .expect("an engine");
        engine.set_approval_eligibility(Arc::new(Anyone));
        let (reply_tx, _reply_rx) = tokio::sync::mpsc::unbounded_channel();
        engine.dispatch(
            &ClientMsg::RegisterPush {
                apns_token: "ab".repeat(32),
                environment: PushEnvironment::Sandbox,
                tz: "UTC".into(),
                capabilities: PushCapabilities {
                    approvals: true,
                    ..Default::default()
                },
            },
            PeerTrust::Paired,
            Some("dev-1"),
            &reply_tx,
        );

        let t0 = chrono::Utc::now()
            .date_naive()
            .and_hms_opt(10, 0, 0)
            .unwrap()
            .and_utc();
        let at = |n: i64| t0 + APPROVAL_SEED_WINDOW + chrono::Duration::seconds(5 + n);
        engine.ingest(
            ServerMsg::MotherJobs {
                jobs: vec![],
                host: Some("sendai".into()),
            },
            t0,
        );
        engine.step_at(t0).await;
        engine.ingest(
            ServerMsg::PerriState {
                tag: "f-00000000".into(),
                queue: vec![],
                current: None,
                jira_site: None,
                host: Some("sendai".into()),
                queue_unfetched: false,
                queue_stale: false,
                queue_hidden: vec![],
                curation: None,
            },
            t0,
        );
        engine.step_at(t0).await;
        let ask = ServerMsg::ApprovalPending {
            tag: "claudia-1".into(),
            count: 1,
            host: Some("sendai".into()),
            devices_may_answer: true,
            agent_class: Some(crate::push::wire::AgentClass::Claudia),
            repo: None,
            repo_owner: None,
        };
        engine.ingest(ask.clone(), at(0));
        engine.step_at(at(31)).await;
        assert_eq!(relay.sent().len(), 1, "the alert");

        // The daemon's path: the frame is retained, the link drops, the purge runs.
        let (tx, mut rx) = broadcast::channel(16);
        let mut cache = BTreeMap::new();
        apply_retention(&mut cache, ask.clone());
        let retained: RetainedCache = Arc::new(Mutex::new(cache));
        purge_host_retained(&retained, "sendai", false);
        assert!(retained.lock().unwrap().is_empty());
        drop(tx);
        while let Ok(msg) = rx.try_recv() {
            engine.ingest(msg, at(300));
        }
        for t in [301, 330, 600] {
            engine.step_at(at(t)).await;
        }
        // The Mac is back, still holding the request.
        engine.ingest(ask, at(302));
        for t in [303, 330, 600, 900] {
            engine.step_at(at(t)).await;
        }
        assert_eq!(relay.sent().len(), 1, "the alert only: {:#?}", relay.sent());
    }

    #[test]
    fn a_registry_update_zeroes_a_dropped_tags_held_approvals_only() {
        let mut cache = BTreeMap::new();
        apply_retention(&mut cache, approvals("kobe", "gone", 3));
        apply_retention(&mut cache, approvals("kobe", "gone-zero", 0));
        apply_retention(&mut cache, approvals("kobe", "listed", 1));
        apply_retention(&mut cache, approvals("kobe", "perri", 1));
        apply_retention(&mut cache, approvals("other", "gone", 1));
        apply_retention(&mut cache, session("kobe", "gone"));
        apply_retention(&mut cache, session("kobe", "gone-zero"));

        let done = apply_retention(&mut cache, registry("kobe", &["listed"]));

        assert_eq!(done.zeroed, [zero_of("kobe", "gone")]);
        assert!(!cache.contains_key("host:kobe:approvals:gone"));
        assert!(!cache.contains_key("host:kobe:session_state:gone"));
        assert!(cache.contains_key("host:kobe:approvals:listed"));
        assert!(
            cache.contains_key("host:kobe:approvals:perri"),
            "built-in stays"
        );
        assert!(cache.contains_key("host:other:approvals:gone"));
    }

    #[test]
    fn a_registry_update_dropping_only_other_kinds_of_frames_zeroes_nothing() {
        let mut cache = BTreeMap::new();
        apply_retention(&mut cache, session("kobe", "gone"));
        apply_retention(
            &mut cache,
            ServerMsg::PerriState {
                tag: "gone".into(),
                queue: vec![],
                current: None,
                jira_site: None,
                host: Some("kobe".into()),
                queue_unfetched: false,
                queue_stale: false,
                queue_hidden: vec![],
                curation: None,
            },
        );
        let done = apply_retention(&mut cache, registry("kobe", &[]));
        assert!(done.zeroed.is_empty());
        assert_eq!(
            cache.keys().collect::<Vec<_>>(),
            ["host:kobe:focuses:"],
            "the per-focus frames went; only the registry itself is kept"
        );
    }

    #[tokio::test]
    async fn the_zero_reaches_a_subscriber_through_the_broadcast_channel_and_is_not_replayed_as_a_count(
    ) {
        let (tx, mut device) = broadcast::channel::<ServerMsg>(16);
        let cache: RetainedCache = Arc::new(Mutex::new(BTreeMap::new()));
        let (republish, _) = tokio::sync::watch::channel(0u64);
        let task = tokio::spawn(retain_broadcasts(
            tx.subscribe(),
            Arc::clone(&cache),
            republish,
            tx.clone(),
        ));
        tx.send(approvals("kobe", "gone", 2)).unwrap();
        tx.send(registry("kobe", &[])).unwrap();

        let mut zero = None;
        for _ in 0..4 {
            let m = tokio::time::timeout(std::time::Duration::from_secs(5), device.recv())
                .await
                .unwrap()
                .unwrap();
            if matches!(&m, ServerMsg::ApprovalPending { count: 0, .. }) {
                zero = Some(m);
                break;
            }
        }
        let zero = zero.expect("a zero was broadcast");
        assert!(matches!(&zero, ServerMsg::ApprovalPending { tag, host, .. }
            if tag == "gone" && host.as_deref() == Some("kobe")));
        task.abort();
        // A late device is never replayed the removed count.
        let replayed = cache
            .lock()
            .unwrap()
            .values()
            .any(|m| matches!(m, ServerMsg::ApprovalPending { count, .. } if *count > 0));
        assert!(!replayed);
        assert!(
            !cache
                .lock()
                .unwrap()
                .contains_key("host:kobe:approvals:gone"),
            "the zero is not stored: {:?}",
            cache.lock().unwrap().keys().collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_zero_for_a_key_that_is_not_held_is_not_stored_but_replaces_a_held_one() {
        let mut cache = BTreeMap::new();
        apply_retention(&mut cache, approvals("kobe", "a", 0));
        assert!(cache.is_empty());
        apply_retention(&mut cache, approvals("kobe", "a", 2));
        apply_retention(&mut cache, approvals("kobe", "a", 0));
        assert!(matches!(
            cache.get("host:kobe:approvals:a"),
            Some(ServerMsg::ApprovalPending { count: 0, .. })
        ));
    }

    fn fill(cache: &mut BTreeMap<String, ServerMsg>) {
        for i in 0..MAX_RETAINED_PER_HOST {
            apply_retention(cache, session("kobe", &format!("cody-{i}")));
        }
    }

    #[test]
    fn a_held_approval_past_the_cap_evicts_a_non_approval_key() {
        let mut cache = BTreeMap::new();
        fill(&mut cache);
        let done = apply_retention(&mut cache, approvals("kobe", "held", 1));
        assert!(done.cap_refused.is_none());
        assert!(cache.contains_key("host:kobe:approvals:held"));
        let kobe = cache.keys().filter(|k| k.starts_with("host:kobe:")).count();
        assert_eq!(kobe, MAX_RETAINED_PER_HOST);
        assert!(cache
            .keys()
            .any(|k| k.starts_with("host:kobe:session_state:")));
    }

    #[test]
    fn the_cap_evicts_a_per_focus_key_and_never_the_focus_list_mother_keys_or_approvals() {
        let mut cache = BTreeMap::new();
        apply_retention(&mut cache, registry("kobe", &["x"]));
        apply_retention(&mut cache, approvals("kobe", "held-0", 1));
        apply_retention(&mut cache, jobs("kobe"));
        // Fill the rest with per-focus keys that sort after the protected ones.
        let mut i = 0;
        while cache.keys().filter(|k| k.starts_with("host:kobe:")).count() < MAX_RETAINED_PER_HOST {
            apply_retention(&mut cache, session("kobe", &format!("s-{i}")));
            i += 1;
        }
        for n in 1..=5 {
            let done = apply_retention(&mut cache, approvals("kobe", &format!("held-{n}"), 1));
            assert!(done.cap_refused.is_none());
        }
        assert!(cache.contains_key("host:kobe:focuses:"));
        assert!(cache.contains_key("host:kobe:approvals:held-0"));
        assert!(cache.keys().any(|k| k.starts_with("host:kobe:mother_jobs")));
        for n in 1..=5 {
            assert!(cache.contains_key(&format!("host:kobe:approvals:held-{n}")));
        }
        assert_eq!(
            cache.keys().filter(|k| k.starts_with("host:kobe:")).count(),
            MAX_RETAINED_PER_HOST
        );
    }

    #[test]
    fn a_held_approval_never_evicts_another_approval_and_is_logged_instead() {
        let mut cache = BTreeMap::new();
        for i in 0..MAX_RETAINED_PER_HOST {
            apply_retention(&mut cache, approvals("kobe", &format!("t-{i}"), 1));
        }
        let done = apply_retention(&mut cache, approvals("kobe", "extra", 1));
        assert_eq!(done.cap_refused.as_deref(), Some("kobe"));
        assert!(!cache.contains_key("host:kobe:approvals:extra"));
        assert_eq!(cache.len(), MAX_RETAINED_PER_HOST);
    }

    #[test]
    fn a_non_approval_or_zero_key_past_the_cap_is_refused_and_existing_keys_still_replace() {
        let mut cache = BTreeMap::new();
        fill(&mut cache);
        let done = apply_retention(&mut cache, session("kobe", "new"));
        assert_eq!(done.cap_refused.as_deref(), Some("kobe"));
        let done = apply_retention(&mut cache, approvals("kobe", "zero", 0));
        assert!(done.cap_refused.is_none(), "a zero is simply not stored");
        assert_eq!(cache.len(), MAX_RETAINED_PER_HOST);
        // An existing key is replaced, not refused.
        let done = apply_retention(&mut cache, session("kobe", "cody-0"));
        assert!(done.cap_refused.is_none());
        // Another host is unaffected.
        let done = apply_retention(&mut cache, approvals("sendai", "t", 1));
        assert!(done.cap_refused.is_none());
    }
}

#[cfg(test)]
mod forwarder_tests {
    //! `forward_broadcasts` on its own: what a connection whose queue is full is
    //! told afterwards about frames the sequencer lost (`SeqHub::lost_frames`).
    use super::*;
    use std::time::Duration;

    fn jobs() -> ServerMsg {
        ServerMsg::MotherJobs {
            jobs: vec![],
            host: None,
        }
    }

    /// A forwarder for a connection following `mother_jobs` and `perri`, its
    /// queue full of numbered frames that nobody reads, then the sequencer
    /// loses frames; then the queue is read down below half. What the queue
    /// holds afterwards, and whether a local connection was told to close.
    async fn a_full_queue_then_lost_frames(local: bool) -> (Vec<ServerMsg>, bool) {
        let hub = SeqHub::new(crate::ipc::peer::SensitiveTags::in_memory());
        let sub = hub.subscribe_counted();
        let (queue_tx, mut queue_rx) = mpsc::channel::<Queued>(CLIENT_QUEUE_CAP);
        let dropping = Arc::new(AtomicBool::new(false));
        let drained = Arc::new(Notify::new());
        let close = Arc::new(Notify::new());
        let (processed_tx, mut processed_rx) = watch::channel(0u64);
        let task = tokio::spawn(forward_broadcasts(
            sub.rx,
            queue_tx,
            ForwardCtl {
                filter: Arc::new(Mutex::new(BroadcastFilter {
                    topics: vec![Topic::MotherJobs, Topic::Perri],
                    presents_approvals: false,
                })),
                dropping: Arc::clone(&dropping),
                drained: Arc::clone(&drained),
                processed: processed_tx,
                close_local: local.then(|| Arc::clone(&close)),
            },
            BTreeMap::new(),
            sub.seen,
            Arc::clone(&hub),
        ));

        // The queue fills (256 frames) and one more is dropped; nothing reads.
        let numbered = CLIENT_QUEUE_CAP as u64 + 1;
        for _ in 0..numbered {
            hub.publish(jobs());
        }
        // The sequencer loses frames: a `Gap` for each numbered topic follows
        // the frames above on the stamped channel.
        hub.lost_frames();
        let sent = numbered + seq::SEQUENCED_TOPICS.len() as u64;
        tokio::time::timeout(
            Duration::from_secs(5),
            processed_rx.wait_for(|got| *got >= sent),
        )
        .await
        .expect("the forwarder got through every frame")
        .unwrap();
        assert!(
            dropping.load(Ordering::Relaxed),
            "the queue is full: dropping"
        );

        // The client reads again; the main loop says so once the queue is below half.
        while queue_rx.len() >= CLIENT_QUEUE_RESUME_BELOW {
            queue_rx.recv().await.expect("a queued frame");
        }
        drained.notify_one();
        tokio::time::timeout(Duration::from_secs(5), async {
            while dropping.load(Ordering::Relaxed) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the forwarder stopped dropping");

        let mut told = Vec::new();
        while let Ok(queued) = queue_rx.try_recv() {
            if let Queued::Gap(gap) = queued {
                told.push(gap);
            }
        }
        let closed = tokio::time::timeout(Duration::from_millis(100), close.notified())
            .await
            .is_ok();
        task.abort();
        (told, closed)
    }

    fn gap_of(told: &[ServerMsg], topic: Topic) -> (u64, u64, GapReason) {
        let named: Vec<_> = told
            .iter()
            .filter_map(|m| match m {
                ServerMsg::Gap {
                    topic: t,
                    from,
                    to,
                    reason,
                    ..
                } if *t == topic => Some((*from, *to, *reason)),
                _ => None,
            })
            .collect();
        assert_eq!(named.len(), 1, "exactly one Gap for {topic:?}: {told:?}");
        named[0]
    }

    async fn the_gap_for_lost_frames_reaches_the_slow_client(local: bool) {
        let (told, closed) = a_full_queue_then_lost_frames(local).await;
        assert!(
            !closed,
            "a lost-frames Gap is not a reason to close a local client"
        );
        assert_eq!(
            told.len(),
            2,
            "one Gap per followed topic, none for the others: {told:?}"
        );
        // mother_jobs: the 257th frame was dropped, and number 258 is the one the
        // sequencer's loss skipped.
        assert_eq!(
            gap_of(&told, Topic::MotherJobs),
            (
                CLIENT_QUEUE_CAP as u64 + 1,
                CLIENT_QUEUE_CAP as u64 + 2,
                GapReason::ClientSlow
            )
        );
        // perri had no frame at all, and still is told the number that was skipped.
        assert_eq!(gap_of(&told, Topic::Perri), (1, 1, GapReason::ClientSlow));
    }

    #[tokio::test]
    async fn a_network_client_with_a_full_queue_is_told_in_a_client_slow_gap_of_the_numbers_the_sequencer_lost(
    ) {
        the_gap_for_lost_frames_reaches_the_slow_client(false).await;
    }

    #[tokio::test]
    async fn a_local_client_with_a_full_queue_is_told_the_same_and_not_closed() {
        the_gap_for_lost_frames_reaches_the_slow_client(true).await;
    }
}

/// The satellite's answer to a decision is judged by the decision gate once
/// more under the registry's own lock, just before it applies (D4): the gate
/// the executor looked at may have closed since.
#[cfg(test)]
mod decide_gate_tests {
    use super::*;
    use crate::ipc::act::decide::{decision_card_digest, DeviceDecide, DeviceDecideResult};
    use crate::ipc::protocol::{DecisionChoice, DeviceDecisionAnswer};
    use std::sync::atomic::{AtomicBool, Ordering};

    const TAG: &str = "cody-a";

    fn choices() -> Vec<DecisionChoice> {
        ["yes", "no"]
            .into_iter()
            .map(|id| DecisionChoice {
                id: id.into(),
                label: format!("Label {id}"),
                detail: None,
                is_default: false,
            })
            .collect()
    }

    struct Open {
        dispatch: LocalDispatch,
        request_id: String,
        digest: String,
        rx: tokio::sync::oneshot::Receiver<crate::ipc::decisions::DecisionOutcome>,
        _dir: tempfile::TempDir,
    }

    fn open_decision() -> Open {
        let dir = tempfile::tempdir().unwrap();
        let dispatch = LocalDispatch::for_test(
            Arc::new(Mutex::new(SessionManager::with_store_path(
                dir.path().join("ids.json"),
            ))),
            dir.path().join("perri"),
        );
        let (request_id, rx, shown) = dispatch.decisions.lock().unwrap().submit(
            TAG.into(),
            "Ship it?".into(),
            None,
            choices(),
            None,
        );
        assert!(shown.is_some());
        let digest = decision_card_digest(&request_id, None, "Ship it?", None, &choices());
        Open {
            dispatch,
            request_id,
            digest,
            rx,
            _dir: dir,
        }
    }

    impl Open {
        fn decide(&self, tag: &str) -> DeviceDecideResult {
            self.dispatch.decide_from_device(
                &DeviceDecide {
                    tag,
                    request_id: &self.request_id,
                    card_digest: &self.digest,
                    answer: &DeviceDecisionAnswer::Choice {
                        choice_id: "yes".into(),
                    },
                    signed_at_ms: chrono::Utc::now().timestamp_millis() as u64,
                    device_name: "Sample iPhone",
                },
                &|| true,
            )
        }

        fn is_open(&mut self) -> bool {
            matches!(
                self.rx.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            )
        }
    }

    #[test]
    fn an_answer_is_applied_while_the_installed_gate_is_open_and_is_focus_closed_after_it_closes() {
        let mut open = open_decision();
        let gate_open = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&gate_open);
        open.dispatch
            .install_decision_gate(Arc::new(move |_| flag.load(Ordering::SeqCst)));

        // The executor's own gate was open a moment ago; now it is closed.
        assert_eq!(open.decide(TAG), DeviceDecideResult::FocusClosed);
        assert!(open.is_open(), "the request stays open");

        gate_open.store(true, Ordering::SeqCst);
        assert_eq!(open.decide(TAG), DeviceDecideResult::Applied);
        assert!(!open.is_open());
    }

    #[test]
    fn an_answer_from_a_device_no_longer_accepted_is_not_applied() {
        let mut open = open_decision();
        open.dispatch.install_decision_gate(Arc::new(|_| true));
        let req = |open: &Open, accepted: bool| {
            open.dispatch.decide_from_device(
                &DeviceDecide {
                    tag: TAG,
                    request_id: &open.request_id,
                    card_digest: &open.digest,
                    answer: &DeviceDecisionAnswer::Choice {
                        choice_id: "yes".into(),
                    },
                    signed_at_ms: chrono::Utc::now().timestamp_millis() as u64,
                    device_name: "Sample iPhone",
                },
                &|| accepted,
            )
        };
        // Withdrawn between the executor's look and the apply: refused, open.
        assert_eq!(req(&open, false), DeviceDecideResult::FocusClosed);
        assert!(open.is_open());
        assert_eq!(req(&open, true), DeviceDecideResult::Applied);
    }

    #[test]
    fn an_answer_is_never_applied_where_no_gate_was_installed() {
        let mut open = open_decision();
        assert_eq!(open.decide(TAG), DeviceDecideResult::FocusClosed);
        assert!(open.is_open());
    }

    #[test]
    fn the_gate_is_asked_for_the_decisions_own_focus() {
        let open = open_decision();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&asked);
        open.dispatch.install_decision_gate(Arc::new(move |tag| {
            log.lock().unwrap().push(tag.to_string());
            true
        }));
        assert_eq!(open.decide(TAG), DeviceDecideResult::Applied);
        assert_eq!(*asked.lock().unwrap(), vec![TAG.to_string()]);
    }

    /// The registry's lock is taken, then the gate runs (which may take other
    /// locks); neither a decide racing the gate's own state changing nor a new
    /// request being raised under the same registry can deadlock.
    #[test]
    fn a_decide_racing_the_gate_changing_and_new_requests_never_deadlocks() {
        let open = open_decision();
        let gate_state = Arc::new(Mutex::new(true));
        let g = Arc::clone(&gate_state);
        open.dispatch
            .install_decision_gate(Arc::new(move |_| *g.lock().unwrap()));
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let stop = Arc::new(AtomicBool::new(false));

        let flipper = {
            let (g, stop, done) = (Arc::clone(&gate_state), Arc::clone(&stop), done_tx.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    let mut on = g.lock().unwrap();
                    *on = !*on;
                }
                let _ = done.send(());
            })
        };
        let raiser = {
            let d = open.dispatch.clone();
            let (stop, done) = (Arc::clone(&stop), done_tx.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    let mut r = d.decisions.lock().unwrap();
                    let _ = r.submit("cody-z".into(), "x".into(), None, choices(), None);
                    r.cancel_tag("cody-z");
                }
                let _ = done.send(());
            })
        };
        let decider = {
            let d = open.dispatch.clone();
            let done = done_tx.clone();
            std::thread::spawn(move || {
                d.decisions.lock().unwrap().cancel_tag(TAG);
                for _ in 0..2_000 {
                    // A fresh request each round, answered with a valid choice:
                    // the gate is asked under the registry's lock whenever the
                    // other checks pass.
                    let (request_id, _rx, _shown) = d.decisions.lock().unwrap().submit(
                        TAG.into(),
                        "Ship it?".into(),
                        None,
                        choices(),
                        None,
                    );
                    let digest =
                        decision_card_digest(&request_id, None, "Ship it?", None, &choices());
                    let got = d.decide_from_device(
                        &DeviceDecide {
                            tag: TAG,
                            request_id: &request_id,
                            card_digest: &digest,
                            answer: &DeviceDecisionAnswer::Choice {
                                choice_id: "yes".into(),
                            },
                            signed_at_ms: chrono::Utc::now().timestamp_millis() as u64,
                            device_name: "Sample iPhone",
                        },
                        &|| true,
                    );
                    assert!(
                        matches!(
                            got,
                            DeviceDecideResult::Applied | DeviceDecideResult::FocusClosed
                        ),
                        "{got:?}"
                    );
                    d.decisions.lock().unwrap().cancel_tag(TAG);
                }
                let _ = done.send(());
            })
        };
        // The decider finishes its rounds; the others then stop. A deadlock is
        // a failure here, not a hang.
        assert!(
            done_rx
                .recv_timeout(std::time::Duration::from_secs(30))
                .is_ok(),
            "a decide, the gate changing and a new request deadlocked"
        );
        stop.store(true, Ordering::SeqCst);
        for t in [flipper, raiser, decider] {
            t.join().unwrap();
        }
    }
}

#[cfg(test)]
mod retain_republish_tests {
    //! `retain_broadcasts` on its own: a lag clears the cache at once, but the
    //! `republish` bump that refills it is rate limited, and the last lag is
    //! always followed by a bump.
    use super::*;
    use std::time::Duration;

    struct Rig {
        tx: broadcast::Sender<ServerMsg>,
        cache: RetainedCache,
        generation: tokio::sync::watch::Receiver<u64>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    impl Rig {
        fn start() -> Rig {
            let (tx, rx) = broadcast::channel::<ServerMsg>(2);
            let cache: RetainedCache = Arc::new(Mutex::new(BTreeMap::new()));
            let (republish, generation) = tokio::sync::watch::channel(0u64);
            let task = tokio::spawn(retain_broadcasts(
                rx,
                Arc::clone(&cache),
                republish,
                tx.clone(),
            ));
            Rig {
                tx,
                cache,
                generation,
                task,
            }
        }

        fn generation(&self) -> u64 {
            *self.generation.borrow()
        }

        /// Make the task lag once and wait until it has handled that lag. The
        /// probe is an entry only a clear removes.
        async fn lag(&self) {
            self.cache
                .lock()
                .unwrap()
                .insert("probe".to_owned(), ServerMsg::Pong);
            for _ in 0..3 {
                let _ = self.tx.send(ServerMsg::Pong);
            }
            for _ in 0..100 {
                if self.cache.lock().unwrap().is_empty() {
                    return;
                }
                tokio::task::yield_now().await;
            }
            panic!("the lag was not handled: the cache was not cleared");
        }

        /// Move the clock on and let the task act on it.
        async fn pass(&self, d: Duration) {
            tokio::time::advance(d).await;
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn fifty_lags_in_a_second_bump_republish_at_most_twice_and_once_more_after_the_last() {
        let rig = Rig::start();
        for _ in 0..50 {
            rig.lag().await;
            assert!(
                rig.generation() <= 2,
                "republish was bumped {} times within the gap",
                rig.generation()
            );
            rig.pass(Duration::from_millis(20)).await;
        }
        let at_the_last_lag = rig.generation();

        rig.pass(REPUBLISH_MIN_GAP + Duration::from_secs(1)).await;
        assert_eq!(
            rig.generation(),
            at_the_last_lag + 1,
            "exactly one trailing bump follows the last lag"
        );

        rig.pass(Duration::from_secs(600)).await;
        assert_eq!(
            rig.generation(),
            at_the_last_lag + 1,
            "nothing is bumped once the trailing bump is done"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_single_lag_bumps_republish_at_once_and_no_bump_follows() {
        let rig = Rig::start();
        rig.lag().await;
        assert_eq!(rig.generation(), 1, "the first lag bumps without waiting");

        rig.pass(Duration::from_secs(600)).await;
        assert_eq!(rig.generation(), 1, "no trailing bump after a lone lag");
    }

    #[tokio::test(start_paused = true)]
    async fn the_cache_is_cleared_at_once_on_a_lag_whose_bump_is_held_back() {
        let rig = Rig::start();
        rig.lag().await;
        assert_eq!(rig.generation(), 1);

        // `lag` returns only once the cache is empty.
        rig.pass(Duration::from_millis(100)).await;
        rig.lag().await;
        assert!(rig.cache.lock().unwrap().is_empty());
        assert_eq!(
            rig.generation(),
            1,
            "the second lag came inside the gap, so its bump waits"
        );

        rig.pass(REPUBLISH_MIN_GAP).await;
        assert_eq!(rig.generation(), 2, "and arrives when the gap ends");
    }

    #[tokio::test(start_paused = true)]
    async fn a_lag_after_a_quiet_gap_bumps_at_once_again() {
        let rig = Rig::start();
        rig.lag().await;
        assert_eq!(rig.generation(), 1);

        rig.pass(REPUBLISH_MIN_GAP + Duration::from_secs(1)).await;
        rig.lag().await;
        assert_eq!(
            rig.generation(),
            2,
            "more than the gap since the last bump: no waiting"
        );

        rig.pass(Duration::from_secs(600)).await;
        assert_eq!(rig.generation(), 2, "and no trailing bump follows");
    }

    #[tokio::test(start_paused = true)]
    async fn a_lag_shortly_after_the_trailing_bump_is_held_back_too() {
        let rig = Rig::start();
        rig.lag().await;
        rig.pass(Duration::from_millis(100)).await;
        rig.lag().await;
        rig.pass(REPUBLISH_MIN_GAP).await;
        assert_eq!(rig.generation(), 2, "the trailing bump has fired");

        rig.pass(Duration::from_millis(100)).await;
        rig.lag().await;
        assert_eq!(
            rig.generation(),
            2,
            "the trailing bump started a new gap, so this lag waits"
        );

        rig.pass(REPUBLISH_MIN_GAP).await;
        assert_eq!(
            rig.generation(),
            3,
            "and its bump arrives when that gap ends"
        );
        rig.pass(Duration::from_secs(600)).await;
        assert_eq!(rig.generation(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_fred_state_sent_once_and_not_repeated_stays_replayable_to_a_later_client() {
        use crate::data::fred_mailbox::MailboxSnapshot;
        let rig = Rig::start();
        let _ = rig.tx.send(ServerMsg::fred_state(
            MailboxSnapshot {
                unread_count: 7,
                ..Default::default()
            },
            Default::default(),
            None,
            Vec::new(),
        ));
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        // Other traffic follows; the fred_state is not sent again.
        for _ in 0..5 {
            let _ = rig.tx.send(ServerMsg::Pong);
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
        }
        rig.pass(Duration::from_secs(600)).await;

        let replayed = retained_matching(&rig.cache, &[Topic::Fred], None);
        assert!(
            matches!(
                replayed.as_slice(),
                [ServerMsg::FredState { mailbox, .. }] if mailbox.unread_count == 7
            ),
            "a client subscribing now should be replayed the one fred_state, got {replayed:?}"
        );
    }
}
