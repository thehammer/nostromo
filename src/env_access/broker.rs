//! Opening a policy tunnel: the whole flow, modelled on
//! [`crate::terminal::remote_request`].
//!
//! For one `env_tunnel_open`, in order, each refusal a closed code
//! ([`TunnelRefusal`]) and an audit line:
//!
//! 1. the policy is loaded (`policy_absent` / `policy_rejected`);
//! 2. the tunnel id is in it (`unknown_tunnel`);
//! 3. a launcher pinned for this tunnel is in the asker's process ancestry
//!    (`launcher_not_sanctioned`) and its file hashes to the pin now
//!    (`launcher_hash_mismatch`);
//! 4. limits: one production and two staging tunnels at once, the same id not
//!    twice (`limit_reached`); one pending prompt per daemon
//!    (`request_pending`); the same id is refused (`request_cooldown`) for
//!    60 s after a denial or a requester that left its prompt, and for 5 min
//!    after a prompt nobody answered;
//! 5. approval: production always, staging writes or reads without a
//!    read-only database user, prompt the operator connections that declared
//!    [`ENV_TUNNEL_CONFIRM`] and only them (none: `no_operator`; deny or
//!    dismiss: `denied`; no answer in 120 s: `timed_out`). A staging read
//!    through a read-only user is auto-allowed (audited, no prompt);
//! 6. spawn the AWS CLI's port-forward on a free local port, in its own
//!    process group, ledgered; ready when the port accepts within 15 s
//!    (`tunnel_failed`, `aws_session_expired`);
//! 7. a supervisor closes it at its TTL, on `env_tunnel_close`, on shutdown,
//!    on a policy change or when it exits: SIGTERM to the group, SIGKILL 5 s
//!    later, audited with the reason. Nothing extends a tunnel.

use std::collections::HashMap;
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use tokio::io::AsyncReadExt;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tracing::{info, warn};
use uuid::Uuid;

use super::launcher::{self, LauncherRefusal};
use super::policy::{
    self, EntryChange, LauncherAspect, LauncherEntry, Policy, PolicyLocation, PolicyState,
    TunnelAspect, TunnelEntry,
};
use super::{aws_profile, EnvClass, TunnelId, ENV_TUNNEL_CONFIRM};
use crate::approvals::audit::{AuditLog, Entry, EnvTunnelFacts, Event};
use crate::approvals::guard::{process_snapshot, ProcessTable};
use crate::ipc::orphans::{self, ChildLedger, Target};
use crate::ipc::peer::PeerTrust;
use crate::ipc::protocol::{
    EnvPolicyPreviewLauncher, EnvPolicyPreviewTunnel, EnvTunnelListEntry, ServerMsg,
};
use crate::terminal::ecs::aws::{child_env, AwsCliSource};

/// How long a prompt waits for the person.
pub const PROMPT_TIMEOUT: Duration = Duration::from_secs(120);
/// How long the spawned port-forward has to start accepting.
pub const READY_TIMEOUT: Duration = Duration::from_secs(15);
/// SIGTERM, then SIGKILL this much later.
pub const KILL_GRACE: Duration = Duration::from_secs(5);
/// After a denial, the same tunnel id is refused for this long. A requester
/// that went away while its prompt was up waits as long.
pub const DENIAL_COOLDOWN: Duration = Duration::from_secs(60);
/// After a prompt nobody answered, the same tunnel id is refused for this
/// long, so an agent cannot put a prompt up every [`PROMPT_TIMEOUT`] to wear
/// the operator down.
pub const TIMEOUT_COOLDOWN: Duration = Duration::from_secs(300);
/// A reload confirm must follow its preview within this long.
pub const PREVIEW_WINDOW: Duration = Duration::from_secs(120);
/// At most this many production tunnels at once.
pub const MAX_PRODUCTION_OPEN: usize = 1;
/// At most this many staging tunnels at once.
pub const MAX_STAGING_OPEN: usize = 2;
/// The ledger file in the state dir.
pub const LEDGER_FILE: &str = "tunnel-processes.json";
/// How often the close and readiness loops look.
const POLL: Duration = Duration::from_millis(100);
/// How often an open tunnel also checks its expiry against the wall clock (the
/// monotonic clock stops while the Mac sleeps).
const WALL_CHECK: Duration = Duration::from_secs(30);
/// How long shutdown waits for tunnels still starting to give up their slot.
const SHUTDOWN_DRAIN: Duration = Duration::from_secs(25);
/// The most of the CLI's output held to classify a failed start.
const MAX_TAIL_BYTES: usize = 4096;
/// The most previews remembered at once.
const MAX_PREVIEWS: usize = 8;

/// Why a tunnel request (or close) was refused. A closed set of codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TunnelRefusal {
    PolicyAbsent,
    PolicyRejected,
    UnknownTunnel,
    LauncherNotSanctioned,
    LauncherHashMismatch,
    LimitReached,
    RequestPending,
    RequestCooldown,
    NoOperator,
    Denied,
    TimedOut,
    TunnelFailed,
    AwsSessionExpired,
    /// The asker went away while the prompt waited.
    RequesterGone,
    /// `env_tunnel_close` for a tunnel that is not open.
    NotOpen,
}

impl TunnelRefusal {
    pub const ALL: [TunnelRefusal; 15] = [
        Self::PolicyAbsent,
        Self::PolicyRejected,
        Self::UnknownTunnel,
        Self::LauncherNotSanctioned,
        Self::LauncherHashMismatch,
        Self::LimitReached,
        Self::RequestPending,
        Self::RequestCooldown,
        Self::NoOperator,
        Self::Denied,
        Self::TimedOut,
        Self::TunnelFailed,
        Self::AwsSessionExpired,
        Self::RequesterGone,
        Self::NotOpen,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Self::PolicyAbsent => "policy_absent",
            Self::PolicyRejected => "policy_rejected",
            Self::UnknownTunnel => "unknown_tunnel",
            Self::LauncherNotSanctioned => "launcher_not_sanctioned",
            Self::LauncherHashMismatch => "launcher_hash_mismatch",
            Self::LimitReached => "limit_reached",
            Self::RequestPending => "request_pending",
            Self::RequestCooldown => "request_cooldown",
            Self::NoOperator => "no_operator",
            Self::Denied => "denied",
            Self::TimedOut => "timed_out",
            Self::TunnelFailed => "tunnel_failed",
            Self::AwsSessionExpired => "aws_session_expired",
            Self::RequesterGone => "requester_gone",
            Self::NotOpen => "not_open",
        }
    }
}

impl From<LauncherRefusal> for TunnelRefusal {
    fn from(r: LauncherRefusal) -> Self {
        match r {
            LauncherRefusal::NotSanctioned => Self::LauncherNotSanctioned,
            LauncherRefusal::HashMismatch => Self::LauncherHashMismatch,
        }
    }
}

/// Why an open tunnel was closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    Ttl,
    Closed,
    Shutdown,
    Exited,
    PolicyChanged,
}

impl CloseReason {
    pub fn code(self) -> &'static str {
        match self {
            Self::Ttl => "ttl",
            Self::Closed => "closed",
            Self::Shutdown => "shutdown",
            Self::Exited => "exited",
            Self::PolicyChanged => "policy_changed",
        }
    }
}

/// One `env_tunnel_open`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRequest {
    pub tunnel_id: String,
    /// The requesting peer's pid (from the socket), when known.
    pub peer_pid: Option<u32>,
}

/// An open tunnel, as the asker is told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    pub tunnel_id: String,
    pub port: u16,
    pub expires_at: DateTime<Utc>,
}

/// A process-group signaller: real signals by default, a recorder in tests.
pub trait GroupSignaller: Send + Sync {
    /// Send `sig` to the process group `pgid`.
    fn signal(&self, pgid: u32, sig: i32);
    /// Is anything left in the group?
    fn alive(&self, pgid: u32) -> bool;
}

/// `killpg(2)` through [`orphans::Target`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemSignaller;

impl GroupSignaller for SystemSignaller {
    fn signal(&self, pgid: u32, sig: i32) {
        Target::Group(pgid).signal(sig);
    }

    fn alive(&self, pgid: u32) -> bool {
        Target::Group(pgid).exists()
    }
}

/// Where audit events go.
pub trait AuditSink: Send + Sync {
    fn record(&self, entry: Entry);
}

impl AuditSink for AuditLog {
    fn record(&self, entry: Entry) {
        if let Err(e) = self.append(&entry) {
            warn!(
                event = entry.event.kind(),
                "could not write the audit log: {e}"
            );
        }
    }
}

/// The process table, read once per request (tests inject their own).
pub type ProcessSource = Arc<dyn Fn() -> Option<ProcessTable> + Send + Sync>;
/// The agent session whose `claude` is one of these pids, if any.
pub type FocusLookup = Arc<dyn Fn(&[u32]) -> Option<String> + Send + Sync>;
/// The wall clock (tests inject a fixed one).
pub type WallClock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// Everything the broker depends on.
pub struct BrokerConfig {
    pub location: PolicyLocation,
    pub aws: AwsCliSource,
    /// `~/.nostromo/env-access`: the AWS files and the tunnel ledger.
    pub state_dir: PathBuf,
    pub audit: Arc<dyn AuditSink>,
    pub processes: ProcessSource,
    pub focus: FocusLookup,
    pub signaller: Arc<dyn GroupSignaller>,
    pub now: WallClock,
    pub prompt_timeout: Duration,
}

impl BrokerConfig {
    /// The real sources for everything but the four given.
    pub fn new(
        location: PolicyLocation,
        aws: AwsCliSource,
        state_dir: PathBuf,
        audit: Arc<dyn AuditSink>,
    ) -> Self {
        Self {
            location,
            aws,
            state_dir,
            audit,
            processes: Arc::new(|| process_snapshot().ok()),
            focus: Arc::new(|_| None),
            signaller: Arc::new(SystemSignaller),
            now: Arc::new(Utc::now),
            prompt_timeout: PROMPT_TIMEOUT,
        }
    }
}

// ── state ────────────────────────────────────────────────────────────────────

struct Operator {
    capabilities: Vec<String>,
    tx: mpsc::UnboundedSender<ServerMsg>,
}

impl Operator {
    fn can_confirm(&self) -> bool {
        self.capabilities.iter().any(|c| c == ENV_TUNNEL_CONFIRM)
    }
}

enum Answer {
    Approved(String),
    Denied(String),
    OperatorGone,
}

struct Pending {
    request_id: String,
    /// The connections that were sent the sheet.
    asked: Vec<String>,
    tx: oneshot::Sender<Answer>,
}

struct OpenTunnel {
    entry: TunnelEntry,
    facts: EnvTunnelFacts,
    port: u16,
    expires_at: DateTime<Utc>,
    close_tx: Option<oneshot::Sender<CloseReason>>,
    task: Option<JoinHandle<()>>,
}

struct Preview {
    conn_key: String,
    at: Instant,
    digest: Option<[u8; 32]>,
}

struct State {
    policy: PolicyState,
    digest: Option<[u8; 32]>,
    operators: HashMap<String, Operator>,
    pending: Option<Pending>,
    cooldowns: HashMap<String, Instant>,
    /// Tunnel ids between acceptance and open (or refusal), with their class
    /// and, once picked, their port.
    opening: HashMap<String, (EnvClass, Option<u16>)>,
    open: HashMap<String, OpenTunnel>,
    previews: HashMap<String, Preview>,
    /// The daemon is stopping: nothing new is reserved or committed.
    closing: bool,
}

/// The daemon's tunnel broker. One per daemon.
pub struct EnvAccessBroker {
    cfg: BrokerConfig,
    ledger: ChildLedger,
    state: Mutex<State>,
    /// One spawn at a time: every tunnel's CLI reads the same daemon-written
    /// AWS config, so one is written, read and checked before the next.
    spawn_lock: tokio::sync::Mutex<()>,
}

impl EnvAccessBroker {
    /// Load the policy (audited and logged with its closed state), sweep what
    /// an earlier run's tunnels left behind, and start.
    pub fn start(cfg: BrokerConfig) -> Arc<Self> {
        let ledger_path = cfg.state_dir.join(LEDGER_FILE);
        let swept = orphans::sweep(&ledger_path, KILL_GRACE);
        if !swept.terminated.is_empty() {
            info!(
                groups = swept.terminated.len(),
                "env access: closed tunnels left by an earlier run"
            );
        }
        let loaded = policy::load_with_digest(&cfg.location);
        let broker = Arc::new(Self {
            ledger: ChildLedger::new(ledger_path),
            spawn_lock: tokio::sync::Mutex::new(()),
            state: Mutex::new(State {
                policy: loaded.state.clone(),
                digest: loaded.digest,
                operators: HashMap::new(),
                pending: None,
                cooldowns: HashMap::new(),
                opening: HashMap::new(),
                open: HashMap::new(),
                previews: HashMap::new(),
                closing: false,
            }),
            cfg,
        });
        broker.audit_policy_state(&loaded.state);
        broker
    }

    /// The policy the broker holds now.
    pub fn policy_state(&self) -> PolicyState {
        self.lock().policy.clone()
    }

    /// What the tunnel watcher does under the policy held now.
    pub fn watcher_status(&self) -> super::watcher::WatcherStatus {
        super::watcher::watcher_status(self.lock().policy.policy().map(|p| p.watcher))
    }

    // ── operator connections ─────────────────────────────────────────────────

    /// A verified operator-app connection, or its capabilities changed. Any
    /// other peer is ignored (and forgotten if it was somehow known).
    pub fn set_operator(
        &self,
        trust: PeerTrust,
        conn_key: &str,
        capabilities: &[String],
        tx: mpsc::UnboundedSender<ServerMsg>,
    ) {
        if trust != PeerTrust::OperatorApp {
            self.remove_operator(conn_key);
            return;
        }
        let mut st = self.lock();
        st.operators.insert(
            conn_key.to_owned(),
            Operator {
                capabilities: capabilities.to_vec(),
                tx,
            },
        );
        end_pending_if_unanswerable(&mut st);
    }

    /// Send `msg` to every operator connection that declared
    /// [`ENV_TUNNEL_CONFIRM`] (the tunnel watcher's notices).
    pub fn notify_operators(&self, msg: &ServerMsg) {
        let st = self.lock();
        for op in st.operators.values().filter(|op| op.can_confirm()) {
            let _ = op.tx.send(msg.clone());
        }
    }

    /// The tunnel processes (each its own group) the broker has ledgered now:
    /// what the tunnel watcher leaves alone.
    pub fn ledgered_pids(&self) -> Vec<u32> {
        self.ledger.pids()
    }

    /// An operator connection went away.
    pub fn remove_operator(&self, conn_key: &str) {
        let mut st = self.lock();
        st.operators.remove(conn_key);
        st.previews.retain(|_, p| p.conn_key != conn_key);
        end_pending_if_unanswerable(&mut st);
    }

    /// The person's answer to the pending prompt. Ignored (`false`) unless it
    /// comes from the verified app, on a connection that was sent the sheet,
    /// for the request that is pending now.
    pub fn answer(
        &self,
        trust: PeerTrust,
        conn_key: &str,
        request_id: &str,
        approve: bool,
    ) -> bool {
        if trust != PeerTrust::OperatorApp {
            return false;
        }
        let mut st = self.lock();
        let matches =
            st.pending.as_ref().is_some_and(|p| {
                p.request_id == request_id && p.asked.iter().any(|c| c == conn_key)
            }) && st
                .operators
                .get(conn_key)
                .is_some_and(Operator::can_confirm);
        if !matches {
            return false;
        }
        let pending = st.pending.take().expect("checked above");
        let answer = if approve {
            Answer::Approved(conn_key.to_owned())
        } else {
            Answer::Denied(conn_key.to_owned())
        };
        let _ = pending.tx.send(answer);
        true
    }

    // ── open ─────────────────────────────────────────────────────────────────

    /// [`Self::open_until`] with an asker that never goes away.
    pub async fn open(self: &Arc<Self>, req: OpenRequest) -> Result<Opened, TunnelRefusal> {
        self.open_until(req, std::future::pending::<()>()).await
    }

    /// Run one open request to its end (see the module docs). `gone`
    /// completes when the asker goes away; a prompt still waiting then ends.
    pub async fn open_until(
        self: &Arc<Self>,
        req: OpenRequest,
        gone: impl Future<Output = ()>,
    ) -> Result<Opened, TunnelRefusal> {
        let mut facts = EnvTunnelFacts {
            tunnel_id: TunnelId::parse(&req.tunnel_id).map(|t| t.to_string()),
            ..Default::default()
        };
        // 1-2. The policy, and the entry.
        let policy = match self.lock().policy.clone() {
            PolicyState::Loaded(p) => p,
            PolicyState::Absent => return Err(self.refuse(&facts, TunnelRefusal::PolicyAbsent)),
            PolicyState::Rejected(_) => {
                return Err(self.refuse(&facts, TunnelRefusal::PolicyRejected))
            }
        };
        let Some(entry) = policy.tunnel(&req.tunnel_id).cloned() else {
            return Err(self.refuse(&facts, TunnelRefusal::UnknownTunnel));
        };
        fill_facts(&mut facts, &entry);

        // 3. Who is asking: the ancestry, the agent session in it, the launcher.
        // (`ps` is bounded by its 2 s timeout; the hash refuses anything but a
        // regular file, so neither can stall a worker for long.)
        let chain = match (req.peer_pid, (self.cfg.processes)()) {
            (Some(pid), Some(table)) => launcher::ancestry(&table, pid),
            _ => Vec::new(),
        };
        let pids: Vec<u32> = chain.iter().map(|(p, _)| *p).collect();
        facts.focus_tag = (self.cfg.focus)(&pids);
        self.audit(Event::EnvTunnelRequested {
            facts: facts.clone(),
        });
        let launcher = launcher::sanctioned(&policy, entry.id.as_str(), &chain)
            .map_err(|r| self.refuse(&facts, r.into()))?;
        facts.launcher = Some(launcher.name.clone());

        // 4. Limits, then the slot (and for a prompt, the sheet).
        let prompt = entry.needs_prompt();
        let (mut reservation, asked) = self
            .reserve(&entry, &facts, prompt)
            .map_err(|r| self.refuse(&facts, r))?;

        // 5. Approval.
        match asked {
            Some((request_id, rx, asked)) => {
                self.await_approval(&entry, &facts, &request_id, rx, &asked, gone)
                    .await?;
            }
            None => self.audit(Event::EnvTunnelAutoAllowed {
                facts: facts.clone(),
            }),
        }

        // The policy may have been reloaded while the person decided.
        if let Some(refusal) = self.still_allowed(&entry) {
            return Err(self.refuse(&facts, refusal));
        }

        // 6. Spawn.
        let port = self
            .pick_port(&policy, entry.id.as_str())
            .ok_or_else(|| self.refuse(&facts, TunnelRefusal::TunnelFailed))?;
        let (mut child, mut group) = self
            .spawn(&entry, port)
            .await
            .map_err(|r| self.refuse(&facts, r))?;
        let pgid = group.pgid;
        let ttl = Duration::from_secs(entry.ttl_secs());
        let expires_at = (self.cfg.now)() + chrono::Duration::seconds(entry.ttl_secs() as i64);
        let (close_tx, close_rx) = oneshot::channel();
        // Commit, under one lock: a reload or a shutdown while the CLI started
        // must not leave a tunnel running that nothing supervises.
        let refused = {
            let mut st = self.lock();
            match refusal_now(&st, &entry) {
                Some(refusal) => Some(refusal),
                None => {
                    st.opening.remove(entry.id.as_str());
                    reservation.committed = true;
                    st.open.insert(
                        entry.id.to_string(),
                        OpenTunnel {
                            entry: entry.clone(),
                            facts: facts.clone(),
                            port,
                            expires_at,
                            close_tx: Some(close_tx),
                            task: None,
                        },
                    );
                    None
                }
            }
        };
        if let Some(refusal) = refused {
            self.stop_group(&mut child, pgid).await;
            self.ledger.forget(pgid);
            group.armed = false;
            return Err(self.refuse(&facts, refusal));
        }
        drop(reservation);
        // From here the supervisor owns the group.
        group.armed = false;
        self.audit(Event::EnvTunnelOpened {
            facts: facts.clone(),
        });
        info!(
            tunnel_id = entry.id.as_str(),
            class = entry.class.as_str(),
            ttl_secs = entry.ttl_secs(),
            "env access: tunnel opened"
        );
        // 7. The supervisor.
        let task = tokio::spawn(Arc::clone(self).supervise(
            entry.id.to_string(),
            child,
            pgid,
            (Instant::now() + ttl, expires_at),
            close_rx,
        ));
        if let Some(t) = self.lock().open.get_mut(entry.id.as_str()) {
            t.task = Some(task);
        }
        Ok(Opened {
            tunnel_id: entry.id.to_string(),
            port,
            expires_at,
        })
    }

    /// Step 5: wait for the person's answer on the sheet `reserve` raised.
    /// `Ok` means approved; every other outcome is the refusal to return. If
    /// this future is dropped while waiting, the guard ends the prompt.
    async fn await_approval(
        &self,
        entry: &TunnelEntry,
        facts: &EnvTunnelFacts,
        request_id: &str,
        mut rx: oneshot::Receiver<Answer>,
        asked: &[String],
        gone: impl Future<Output = ()>,
    ) -> Result<(), TunnelRefusal> {
        let mut pending = PendingGuard {
            broker: self,
            request_id,
            asked,
            armed: true,
        };
        let answer = tokio::select! {
            answer = tokio::time::timeout(self.cfg.prompt_timeout, &mut rx) => match answer {
                Ok(answer) => Ok(answer),
                Err(timed_out) if pending.end("timed_out") => Err(timed_out),
                // An answer that raced the timeout already took the prompt: it counts.
                Err(_) => Ok((&mut rx).await),
            },
            () = gone => {
                if pending.end("requester_gone") {
                    self.cool_down(entry, DENIAL_COOLDOWN);
                }
                return Err(self.refuse(facts, TunnelRefusal::RequesterGone));
            }
        };
        pending.armed = false;
        match answer {
            Ok(Ok(Answer::Approved(conn))) => {
                self.resolve(request_id, "approved", asked);
                self.audit(Event::EnvTunnelApproved {
                    facts: facts.clone(),
                    approver: approver(&conn),
                });
                Ok(())
            }
            Ok(Ok(Answer::Denied(conn))) => {
                self.resolve(request_id, "denied", asked);
                self.cool_down(entry, DENIAL_COOLDOWN);
                self.audit(Event::EnvTunnelDenied {
                    facts: facts.clone(),
                    approver: approver(&conn),
                });
                Err(TunnelRefusal::Denied)
            }
            Ok(Ok(Answer::OperatorGone)) | Ok(Err(_)) => {
                self.resolve(request_id, "operator_gone", asked);
                Err(self.refuse(facts, TunnelRefusal::NoOperator))
            }
            Err(_) => {
                self.cool_down(entry, TIMEOUT_COOLDOWN);
                self.audit(Event::EnvTunnelTimedOut {
                    facts: facts.clone(),
                });
                Err(TunnelRefusal::TimedOut)
            }
        }
    }

    /// Refuse new requests for `entry` (`request_cooldown`) for `how_long`.
    fn cool_down(&self, entry: &TunnelEntry, how_long: Duration) {
        self.lock()
            .cooldowns
            .insert(entry.id.to_string(), Instant::now() + how_long);
    }

    /// `None` while the daemon is not stopping and the loaded policy still
    /// holds exactly this entry; else the refusal that fits.
    fn still_allowed(&self, entry: &TunnelEntry) -> Option<TunnelRefusal> {
        refusal_now(&self.lock(), entry)
    }

    /// Step 4: the limits, the slot and (for a prompt) the sheet, under one lock.
    fn reserve<'b>(
        &'b self,
        entry: &TunnelEntry,
        facts: &EnvTunnelFacts,
        prompt: bool,
    ) -> Result<(Reservation<'b>, Option<Asked>), TunnelRefusal> {
        let id = entry.id.to_string();
        let mut st = self.lock();
        if st.closing {
            return Err(TunnelRefusal::TunnelFailed);
        }
        let busy = st.open.contains_key(&id) || st.opening.contains_key(&id);
        let same_class = st
            .open
            .values()
            .map(|t| t.entry.class)
            .chain(st.opening.values().map(|(c, _)| *c))
            .filter(|c| *c == entry.class)
            .count();
        let max = match entry.class {
            EnvClass::Production => MAX_PRODUCTION_OPEN,
            EnvClass::Staging => MAX_STAGING_OPEN,
        };
        // A prompt already waiting is the first thing to say: its tunnel holds
        // a slot until the person answers.
        if prompt && st.pending.is_some() {
            return Err(TunnelRefusal::RequestPending);
        }
        if busy || same_class >= max {
            return Err(TunnelRefusal::LimitReached);
        }
        let now = Instant::now();
        st.cooldowns.retain(|_, until| *until > now);
        if st.cooldowns.contains_key(&id) {
            return Err(TunnelRefusal::RequestCooldown);
        }
        let asked = if prompt {
            let conns: Vec<(String, mpsc::UnboundedSender<ServerMsg>)> = st
                .operators
                .iter()
                .filter(|(_, o)| o.can_confirm())
                .map(|(k, o)| (k.clone(), o.tx.clone()))
                .collect();
            if conns.is_empty() {
                return Err(TunnelRefusal::NoOperator);
            }
            let request_id = Uuid::new_v4().to_string();
            let expires_at = (self.cfg.now)()
                + chrono::Duration::from_std(self.cfg.prompt_timeout).unwrap_or_default();
            let sheet = ServerMsg::EnvTunnelConfirmRequest {
                request_id: request_id.clone(),
                tunnel_id: id.clone(),
                class: entry.class,
                access: entry.access,
                host_class: entry.host_class.clone(),
                launcher: facts.launcher.clone().unwrap_or_default(),
                ttl_secs: entry.ttl_secs(),
                focus_tag: facts.focus_tag.clone(),
                expires_at: rfc3339(expires_at),
            };
            for (_, tx) in &conns {
                let _ = tx.send(sheet.clone());
            }
            let (tx, rx) = oneshot::channel();
            let asked: Vec<String> = conns.into_iter().map(|(k, _)| k).collect();
            st.pending = Some(Pending {
                request_id: request_id.clone(),
                asked: asked.clone(),
                tx,
            });
            Some((request_id, rx, asked))
        } else {
            None
        };
        st.opening.insert(id.clone(), (entry.class, None));
        Ok((
            Reservation {
                broker: self,
                tunnel_id: id,
                committed: false,
            },
            asked,
        ))
    }

    /// A free port in the policy's range: not held by another tunnel, and
    /// bindable on `127.0.0.1` right now.
    fn pick_port(&self, policy: &Policy, tunnel_id: &str) -> Option<u16> {
        let mut st = self.lock();
        let taken: Vec<u16> = st
            .open
            .values()
            .map(|t| t.port)
            .chain(st.opening.values().filter_map(|(_, p)| *p))
            .collect();
        let port = (policy.ports.first..=policy.ports.last)
            .find(|p| !taken.contains(p) && TcpListener::bind((Ipv4Addr::LOCALHOST, *p)).is_ok())?;
        if let Some(slot) = st.opening.get_mut(tunnel_id) {
            slot.1 = Some(port);
        }
        Some(port)
    }

    /// Step 6: write the daemon's AWS files and start the port-forward; ready
    /// when the port accepts.
    async fn spawn(
        &self,
        entry: &TunnelEntry,
        port: u16,
    ) -> Result<(tokio::process::Child, GroupGuard), TunnelRefusal> {
        let _one_at_a_time = self.spawn_lock.lock().await;
        let cli = self
            .cfg
            .aws
            .resolve()
            .map_err(|_| TunnelRefusal::TunnelFailed)?;
        let files = aws_profile::write_files(&self.cfg.state_dir, entry).map_err(|e| {
            warn!("env access: could not write the AWS config: {e}");
            TunnelRefusal::TunnelFailed
        })?;
        let mut env: Vec<(String, String)> = child_env(&cli)
            .into_iter()
            .filter(|(k, _)| k != "AWS_CONFIG_FILE" && k != "AWS_SHARED_CREDENTIALS_FILE")
            .collect();
        env.push((
            "AWS_CONFIG_FILE".into(),
            files.config.to_string_lossy().into_owned(),
        ));
        env.push((
            "AWS_SHARED_CREDENTIALS_FILE".into(),
            files.credentials.to_string_lossy().into_owned(),
        ));
        let mut command = tokio::process::Command::new(&cli.exe);
        command
            .args(tunnel_args(entry, port))
            .env_clear()
            .envs(env)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|e| {
            warn!("env access: could not start the AWS CLI: {e}");
            TunnelRefusal::TunnelFailed
        })?;
        let Some(pgid) = child.id() else {
            return Err(TunnelRefusal::TunnelFailed);
        };
        self.ledger.record(pgid, true, &cli.exe);
        // Should this future be dropped from here on (the runtime stopping),
        // the group dies with it rather than outlive every record of it.
        let mut group = GroupGuard {
            pgid,
            signaller: Arc::clone(&self.cfg.signaller),
            armed: true,
        };
        let tail = Arc::new(Mutex::new(Vec::<u8>::new()));
        let mut drains = Vec::new();
        if let Some(out) = child.stdout.take() {
            drains.push(tokio::spawn(drain(out, Arc::clone(&tail))));
        }
        if let Some(err) = child.stderr.take() {
            drains.push(tokio::spawn(drain(err, Arc::clone(&tail))));
        }
        let mut outcome = wait_ready(&mut child, port, &tail).await;
        // The CLI read the files when it started: if they are not what the
        // daemon wrote, another process swapped the identity. Refuse.
        if matches!(outcome, Ready::Yes) && !aws_profile::files_unchanged(&files, entry) {
            warn!("env access: the AWS config changed under the CLI; tunnel refused");
            outcome = Ready::TimedOut;
        }
        match outcome {
            Ready::Yes => Ok((child, group)),
            outcome => {
                self.stop_group(&mut child, pgid).await;
                self.ledger.forget(pgid);
                group.armed = false;
                // The group is gone, so its pipes close: read what it said to
                // the end (bounded in real time, off the async clock).
                let read_all = async {
                    for d in drains {
                        let _ = d.await;
                    }
                };
                tokio::select! {
                    () = read_all => {}
                    _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_secs(1))) => {}
                }
                let text = String::from_utf8_lossy(&tail.lock().unwrap_or_else(|e| e.into_inner()))
                    .into_owned();
                let expired = matches!(outcome, Ready::Exited)
                    && crate::terminal::ecs::classify::classify_connect_failure(&text, "")
                        .reason_code
                        == "sso_expired";
                Err(if expired {
                    TunnelRefusal::AwsSessionExpired
                } else {
                    TunnelRefusal::TunnelFailed
                })
            }
        }
    }

    /// Step 7: hold the tunnel until its TTL, a close, or its exit; then stop
    /// its group, forget it and audit why.
    async fn supervise(
        self: Arc<Self>,
        tunnel_id: String,
        mut child: tokio::process::Child,
        pgid: u32,
        (deadline, expires_at): (Instant, DateTime<Utc>),
        mut close_rx: oneshot::Receiver<CloseReason>,
    ) {
        let reason = loop {
            tokio::select! {
                () = tokio::time::sleep_until(deadline) => break CloseReason::Ttl,
                // The monotonic deadline does not count time the Mac slept.
                () = tokio::time::sleep(WALL_CHECK) => {
                    if (self.cfg.now)() >= expires_at {
                        break CloseReason::Ttl;
                    }
                }
                r = &mut close_rx => break r.unwrap_or(CloseReason::Closed),
                _ = child.wait() => break CloseReason::Exited,
            }
        };
        if reason != CloseReason::Exited {
            self.stop_group(&mut child, pgid).await;
        } else if self.cfg.signaller.alive(pgid) {
            // The CLI is gone; its plugin may not be.
            self.stop_group(&mut child, pgid).await;
        }
        self.ledger.forget(pgid);
        let removed = self.lock().open.remove(&tunnel_id);
        let facts = removed.map(|t| t.facts).unwrap_or_else(|| EnvTunnelFacts {
            tunnel_id: Some(tunnel_id.clone()),
            ..Default::default()
        });
        info!(
            tunnel_id = tunnel_id.as_str(),
            reason = reason.code(),
            "env access: tunnel closed"
        );
        self.audit(Event::EnvTunnelClosed {
            facts,
            reason: reason.code().into(),
        });
    }

    /// SIGTERM the group, then SIGKILL it if anything is left after [`KILL_GRACE`].
    async fn stop_group(&self, child: &mut tokio::process::Child, pgid: u32) {
        let sig = &self.cfg.signaller;
        sig.signal(pgid, libc::SIGTERM);
        let deadline = Instant::now() + KILL_GRACE;
        // The CLI's own exit (reaped here) ends the wait at once; what else is
        // in its group (the plugin) gets the rest of the grace.
        let _ = tokio::time::timeout_at(deadline, child.wait()).await;
        while sig.alive(pgid) && Instant::now() < deadline {
            tokio::time::sleep(POLL).await;
        }
        if !sig.alive(pgid) {
            return;
        }
        sig.signal(pgid, libc::SIGKILL);
        let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
    }

    // ── close, list, shutdown ────────────────────────────────────────────────

    /// Close the tunnel `tunnel_id` (`not_open` when it is not).
    pub async fn close(&self, tunnel_id: &str) -> Result<(), TunnelRefusal> {
        self.close_with(tunnel_id, CloseReason::Closed)
            .await
            .then_some(())
            .ok_or(TunnelRefusal::NotOpen)
    }

    async fn close_with(&self, tunnel_id: &str, reason: CloseReason) -> bool {
        let (tx, task) = {
            let mut st = self.lock();
            let Some(t) = st.open.get_mut(tunnel_id) else {
                return false;
            };
            (t.close_tx.take(), t.task.take())
        };
        if let Some(tx) = tx {
            let _ = tx.send(reason);
        }
        if let Some(task) = task {
            let _ = task.await;
        }
        true
    }

    /// The tunnels open now.
    pub fn list(&self) -> Vec<EnvTunnelListEntry> {
        let st = self.lock();
        let mut list: Vec<EnvTunnelListEntry> = st
            .open
            .values()
            .map(|t| EnvTunnelListEntry {
                tunnel_id: t.entry.id.to_string(),
                class: t.entry.class,
                access: t.entry.access,
                host_class: t.entry.host_class.clone(),
                port: t.port,
                expires_at: rfc3339(t.expires_at),
            })
            .collect();
        list.sort_by(|a, b| a.tunnel_id.cmp(&b.tunnel_id));
        list
    }

    /// The daemon is stopping: refuse anything new, end a waiting prompt,
    /// close every tunnel (all at once, so the grace periods overlap), wait for
    /// those still starting to give up, then remove the ledger. Anything still
    /// running after [`SHUTDOWN_DRAIN`] keeps its record for the next start's
    /// sweep.
    pub async fn shutdown(&self) {
        let tasks: Vec<JoinHandle<()>> = {
            let mut st = self.lock();
            st.closing = true;
            if let Some(p) = st.pending.take() {
                let _ = p.tx.send(Answer::OperatorGone);
            }
            st.open
                .values_mut()
                .filter_map(|t| {
                    if let Some(tx) = t.close_tx.take() {
                        let _ = tx.send(CloseReason::Shutdown);
                    }
                    t.task.take()
                })
                .collect()
        };
        for task in tasks {
            let _ = task.await;
        }
        let drained = async {
            loop {
                {
                    let st = self.lock();
                    if st.open.is_empty() && st.opening.is_empty() {
                        return;
                    }
                }
                tokio::time::sleep(POLL).await;
            }
        };
        if tokio::time::timeout(SHUTDOWN_DRAIN, drained).await.is_ok() {
            self.ledger.clear();
        } else {
            warn!("env access: tunnels still starting at shutdown; left for the next sweep");
        }
    }

    // ── policy reload ────────────────────────────────────────────────────────

    /// Validate the policy file now and describe it, for the operator app to
    /// confirm. `None` (ignored) for any other peer.
    pub fn preview(&self, trust: PeerTrust, conn_key: &str) -> Option<ServerMsg> {
        if trust != PeerTrust::OperatorApp {
            return None;
        }
        let loaded = policy::load_with_digest(&self.cfg.location);
        let preview_id = Uuid::new_v4().to_string();
        let mut st = self.lock();
        let now = Instant::now();
        st.previews
            .retain(|_, p| now.saturating_duration_since(p.at) < PREVIEW_WINDOW);
        if st.previews.len() >= MAX_PREVIEWS {
            st.previews.clear();
        }
        st.previews.insert(
            preview_id.clone(),
            Preview {
                conn_key: conn_key.to_owned(),
                at: now,
                digest: loaded.digest,
            },
        );
        let current = st.policy.policy().cloned();
        let current_code = st.policy.code();
        drop(st);
        self.audit(Event::EnvPolicyReloadPreviewed {
            approver: approver(conn_key),
        });
        let candidate = loaded.state.policy().map(Arc::as_ref);
        let old = current.as_deref();
        let changes = policy::diff(old, candidate);
        let tunnel = |t: &TunnelEntry, change: EntryChange, changed: Vec<TunnelAspect>| {
            EnvPolicyPreviewTunnel {
                id: t.id.to_string(),
                class: t.class,
                access: t.access,
                host_class: t.host_class.clone(),
                ttl_secs: t.ttl_secs(),
                read_only_db_user: t.read_only_db_user,
                change: Some(change),
                changed,
            }
        };
        let launcher = |l: &LauncherEntry, change: EntryChange, changed: Vec<LauncherAspect>| {
            EnvPolicyPreviewLauncher {
                name: l.name.clone(),
                tunnels: l.tunnels.clone(),
                hash_changed: change != EntryChange::Removed
                    && old
                        .and_then(|c| c.launcher(&l.name))
                        .is_none_or(|o| o.sha256 != l.sha256),
                change: Some(change),
                changed,
            }
        };
        let (tunnels, launchers) = match candidate {
            Some(p) => (
                p.tunnels
                    .iter()
                    .zip(changes.tunnels)
                    .map(|(t, d)| tunnel(t, d.change, d.aspects))
                    .collect(),
                p.launchers
                    .iter()
                    .zip(changes.launchers)
                    .map(|(l, d)| launcher(l, d.change, d.aspects))
                    .collect(),
            ),
            None => (Vec::new(), Vec::new()),
        };
        let removed_tunnels = changes
            .removed_tunnels
            .iter()
            .filter_map(|id| old.and_then(|c| c.tunnel(id)))
            .map(|t| tunnel(t, EntryChange::Removed, Vec::new()))
            .collect();
        let removed_launchers = changes
            .removed_launchers
            .iter()
            .filter_map(|name| old.and_then(|c| c.launcher(name)))
            .map(|l| launcher(l, EntryChange::Removed, Vec::new()))
            .collect();
        Some(ServerMsg::EnvPolicyPreview {
            preview_id,
            state: loaded.state.code().into(),
            reason: loaded.state.reason_code().map(Into::into),
            tunnels,
            launchers,
            current: Some(current_code.into()),
            removed_tunnels,
            removed_launchers,
            watcher: candidate.map(|p| p.watcher),
            settings_changed: changes.settings,
        })
    }

    /// Load what the preview `preview_id` showed: only for the same operator
    /// connection, within [`PREVIEW_WINDOW`], and with the file unchanged
    /// since. Open tunnels whose entry vanished or changed are closed
    /// (`policy_changed`). `None` (ignored) for any peer but the operator app.
    pub async fn confirm_reload(
        &self,
        trust: PeerTrust,
        conn_key: &str,
        preview_id: &str,
    ) -> Option<ServerMsg> {
        if trust != PeerTrust::OperatorApp {
            return None;
        }
        let preview = {
            let mut st = self.lock();
            match st.previews.get(preview_id) {
                Some(p) if p.conn_key == conn_key => st.previews.remove(preview_id),
                _ => None,
            }
        };
        let refused = |code: &str| {
            let st = self.lock();
            Some(ServerMsg::EnvPolicyState {
                state: st.policy.code().into(),
                reason: st.policy.reason_code().map(Into::into),
                refused: Some(code.into()),
                watcher: Some(super::watcher::watcher_status(
                    st.policy.policy().map(|p| p.watcher),
                )),
            })
        };
        let Some(preview) = preview else {
            return refused("preview_unknown");
        };
        if Instant::now().saturating_duration_since(preview.at) >= PREVIEW_WINDOW {
            return refused("preview_expired");
        }
        let loaded = policy::load_with_digest(&self.cfg.location);
        if loaded.digest != preview.digest {
            return refused("preview_stale");
        }
        let changed: Vec<String> = {
            let mut st = self.lock();
            st.policy = loaded.state.clone();
            st.digest = loaded.digest;
            let new = st.policy.policy().cloned();
            st.open
                .iter()
                .filter(|(id, t)| new.as_ref().and_then(|p| p.tunnel(id)) != Some(&t.entry))
                .map(|(id, _)| id.clone())
                .collect()
        };
        self.audit(Event::EnvPolicyReloadConfirmed {
            approver: approver(conn_key),
            reason: loaded.state.reason_code().map(Into::into),
        });
        self.audit_policy_state(&loaded.state);
        for id in changed {
            self.close_with(&id, CloseReason::PolicyChanged).await;
        }
        Some(ServerMsg::EnvPolicyState {
            state: loaded.state.code().into(),
            reason: loaded.state.reason_code().map(Into::into),
            refused: None,
            watcher: Some(self.watcher_status()),
        })
    }

    // ── helpers ──────────────────────────────────────────────────────────────

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn audit(&self, event: Event) {
        self.cfg.audit.record(Entry::new(event, (self.cfg.now)()));
    }

    fn audit_policy_state(&self, state: &PolicyState) {
        match state {
            PolicyState::Loaded(_) => {
                info!(state = "loaded", "env access: policy loaded");
                self.audit(Event::EnvPolicyLoaded {});
            }
            PolicyState::Absent => info!(state = "absent", "env access: no policy; no tunnels"),
            PolicyState::Rejected(r) => {
                warn!(
                    state = "rejected",
                    reason = r.code(),
                    "env access: policy rejected; no tunnels"
                );
                self.audit(Event::EnvPolicyRejected {
                    reason: r.code().into(),
                });
            }
        }
    }

    /// Audit and log a refusal; the refusal, for `?`.
    fn refuse(&self, facts: &EnvTunnelFacts, refusal: TunnelRefusal) -> TunnelRefusal {
        info!(
            tunnel_id = facts.tunnel_id.as_deref().unwrap_or(""),
            code = refusal.code(),
            "env access: tunnel refused"
        );
        self.audit(Event::EnvTunnelRefused {
            facts: facts.clone(),
            code: refusal.code().into(),
        });
        refusal
    }

    /// Close the sheet on the connections that were sent it (those still here).
    fn resolve(&self, request_id: &str, outcome: &str, asked: &[String]) {
        let st = self.lock();
        let msg = ServerMsg::EnvTunnelResolved {
            request_id: request_id.to_owned(),
            outcome: outcome.to_owned(),
        };
        for op in asked.iter().filter_map(|k| st.operators.get(k)) {
            let _ = op.tx.send(msg.clone());
        }
    }
}

/// The pending prompt ends with `operator_gone` when no connection that was
/// sent it can still answer.
fn end_pending_if_unanswerable(st: &mut State) {
    let answerable = st.pending.as_ref().is_none_or(|p| {
        p.asked
            .iter()
            .any(|k| st.operators.get(k).is_some_and(Operator::can_confirm))
    });
    if !answerable {
        if let Some(p) = st.pending.take() {
            let _ = p.tx.send(Answer::OperatorGone);
        }
    }
}

/// A raised prompt: its id, the receiver for the answer and the connections
/// that were sent the sheet.
type Asked = (String, oneshot::Receiver<Answer>, Vec<String>);

/// `None` while the daemon is not stopping and the loaded policy still holds
/// exactly `entry`; else the refusal that fits the policy now.
fn refusal_now(st: &State, entry: &TunnelEntry) -> Option<TunnelRefusal> {
    if st.closing {
        return Some(TunnelRefusal::TunnelFailed);
    }
    match &st.policy {
        PolicyState::Loaded(p) if p.tunnel(entry.id.as_str()) == Some(entry) => None,
        PolicyState::Loaded(_) => Some(TunnelRefusal::UnknownTunnel),
        PolicyState::Absent => Some(TunnelRefusal::PolicyAbsent),
        PolicyState::Rejected(_) => Some(TunnelRefusal::PolicyRejected),
    }
}

/// Holds a tunnel id's slot between acceptance and open; frees it when dropped
/// (unless the open committed it). Never dropped under the broker lock.
struct Reservation<'b> {
    broker: &'b EnvAccessBroker,
    tunnel_id: String,
    committed: bool,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.broker.lock().opening.remove(&self.tunnel_id);
        }
    }
}

/// A started CLI's process group, killed outright if the open is abandoned
/// before a supervisor (or a refusal) takes charge of it.
struct GroupGuard {
    pgid: u32,
    signaller: Arc<dyn GroupSignaller>,
    armed: bool,
}

impl Drop for GroupGuard {
    fn drop(&mut self) {
        if self.armed && self.signaller.alive(self.pgid) {
            self.signaller.signal(self.pgid, libc::SIGKILL);
        }
    }
}

/// Ends the pending prompt if the open is abandoned while it waits.
struct PendingGuard<'b> {
    broker: &'b EnvAccessBroker,
    request_id: &'b str,
    asked: &'b [String],
    armed: bool,
}

impl PendingGuard<'_> {
    /// Drop the pending prompt (if it is still this one) and close its sheet.
    /// `true` when it ended it; `false` when an answer (or anything else) had
    /// already taken it.
    fn end(&mut self, outcome: &str) -> bool {
        self.armed = false;
        let was_pending = {
            let mut st = self.broker.lock();
            let ours = st
                .pending
                .as_ref()
                .is_some_and(|p| p.request_id == self.request_id);
            ours.then(|| st.pending.take())
        };
        let ended = was_pending.is_some();
        if ended {
            self.broker.resolve(self.request_id, outcome, self.asked);
        }
        ended
    }
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.end("requester_gone");
        }
    }
}

fn fill_facts(facts: &mut EnvTunnelFacts, entry: &TunnelEntry) {
    facts.tunnel_id = Some(entry.id.to_string());
    facts.class = Some(entry.class.as_str().into());
    facts.access = Some(entry.access.as_str().into());
    facts.host_class = Some(entry.host_class.clone());
    facts.ttl_secs = Some(entry.ttl_secs());
}

fn approver(conn_key: &str) -> String {
    format!("operator_app:{conn_key}")
}

fn rfc3339(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// The CLI's argv after the program: the port-forward to the entry's remote
/// host through its bastion, with the daemon's own profile.
pub fn tunnel_args(entry: &TunnelEntry, port: u16) -> Vec<String> {
    vec![
        "ssm".into(),
        "start-session".into(),
        "--target".into(),
        entry.target.clone(),
        "--document-name".into(),
        "AWS-StartPortForwardingSessionToRemoteHost".into(),
        "--parameters".into(),
        format!(
            "host={},portNumber={},localPortNumber={port}",
            entry.remote_host, entry.remote_port
        ),
        "--profile".into(),
        aws_profile::profile_name(entry.id.as_str()),
        "--region".into(),
        entry.region.clone(),
    ]
}

/// Keep the last [`MAX_TAIL_BYTES`] of a stream; read it to its end so the
/// child never blocks on a full pipe.
async fn drain(mut stream: impl tokio::io::AsyncRead + Unpin, tail: Arc<Mutex<Vec<u8>>>) {
    let mut buf = [0u8; 1024];
    loop {
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                let mut t = tail.lock().unwrap_or_else(|e| e.into_inner());
                t.extend_from_slice(&buf[..n]);
                let excess = t.len().saturating_sub(MAX_TAIL_BYTES);
                t.drain(..excess);
            }
        }
    }
}

enum Ready {
    Yes,
    Exited,
    TimedOut,
}

/// What the session-manager plugin prints once it has bound the local port.
fn port_opened_marker(port: u16) -> String {
    format!("Port {port} opened")
}

/// Wait (in real time: the probe runs off the async clock) for the tunnel to
/// be up, the child to exit, or [`READY_TIMEOUT`]. Up means the plugin said it
/// opened `port`, the port accepts, and the child is still running: a port
/// that accepts without the first (another process took it between the
/// daemon's bind test and the plugin's bind) is not this tunnel.
async fn wait_ready(
    child: &mut tokio::process::Child,
    port: u16,
    tail: &Arc<Mutex<Vec<u8>>>,
) -> Ready {
    let deadline = std::time::Instant::now() + READY_TIMEOUT;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let marker = port_opened_marker(port);
    loop {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return Ready::Exited;
        }
        let announced = {
            let t = tail.lock().unwrap_or_else(|e| e.into_inner());
            String::from_utf8_lossy(&t).contains(&marker)
        };
        let accepted = tokio::task::spawn_blocking(move || {
            std::thread::sleep(POLL);
            announced && TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok()
        })
        .await
        .unwrap_or(false);
        if accepted && matches!(child.try_wait(), Ok(None)) {
            return Ready::Yes;
        }
        if std::time::Instant::now() >= deadline {
            return Ready::TimedOut;
        }
    }
}
