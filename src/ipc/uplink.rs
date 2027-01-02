//! A satellite's uplink: the daemon dials its primary, publishes what its own
//! clients see (filtered by its egress profile and stamped with its host name),
//! answers the few reads the primary routes down, and carries its local
//! clients' device-administration verbs up the same socket.
//!
//! Everything here is outbound. Nothing listens, and nothing the primary sends
//! is acted on beyond: the six routable read verbs (a `personal` satellite
//! only), and the device-administration answers for the verbs this satellite
//! itself relayed. Every other frame from the primary is dropped (B10: no
//! approval, decision, Mother or session-driving verb is ever dispatched from
//! an uplink).
//!
//! What leaves is judged twice: by the [`Forwarder`] here, and again by the
//! primary's `router::ingest_from_satellite`. The forwarder runs the
//! primary's own check on every frame it is about to send, so it never sends
//! what the primary would drop, and a nothing-administrative frame is ever
//! echoed upward: it only forwards host-carrying state variants.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use futures::{SinkExt, StreamExt};
use rand::RngCore;
use tokio::sync::{broadcast, mpsc};
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, error, info, warn};

use crate::approvals::device::ApprovalsGate;
use crate::config::{SatelliteSetup, UplinkTransport};
use crate::ipc::act::acceptances::{self, AcceptError, AcceptanceStore};
use crate::ipc::act::activity_log::ActivityLog;
use crate::ipc::act::attach_view::{self, AttachView, ViewInput};
use crate::ipc::act::decide::{DecisionsGate, DeviceDecide, DeviceDecideResult};
use crate::ipc::act::executor::{
    ActExecutor, ActTarget, CardView, HeldQuestion, LaterTurn, StopResult,
};
use crate::ipc::act::session::{SessionChoice, SessionDone, SessionPlan};
use crate::ipc::act::ActRefusal;
use crate::ipc::chat_safe::{self, is_chat_safe};
use crate::ipc::device_sharing::KeptWire;
use crate::ipc::devices::{Egress, SatelliteAdmin};
use crate::ipc::peer::{
    outbound, outbound_for_personal_host, redact_for_uplink_metadata, withheld_msg, PeerTrust,
    SensitiveTags,
};
use crate::ipc::protocol::{
    AttachRefusal, ClientMsg, DecisionStay, HelloRole, NewSessionGate, ServerMsg, Topic,
    UplinkSecurity, PROTOCOL_VERSION,
};
use crate::ipc::router::{
    ingest_from_satellite, server_msg_host, server_msg_tag, MsgTag, SatelliteRecord,
};
use crate::ipc::server::{message_matches_topics, LocalDispatch};
use crate::ipc::stream_json::TurnBlock;
use crate::ipc::uplink_jobs_cap::{self, JOBS_FRAME_BUDGET, PRIMARY_PUBLISH_CAP};
use crate::ipc::uplink_redact::{pseudonymous_tag, tag_ok_request_id};
use crate::ipc::uplink_wire::UplinkFrame;
use crate::push::wire::AgentClass;

use super::ws::FEATURE_UPLINK;
use crate::ipc::tls::ConnectFail;

/// First step of the reconnect backoff, and its cap.
const BACKOFF_START: Duration = Duration::from_secs(1);
const BACKOFF_CAP: Duration = Duration::from_secs(60);
/// How long a satellite waits before trying a primary that does not advertise
/// `"uplink"` again.
const NO_UPLINK_RETRY: Duration = Duration::from_secs(600);
/// How often a sleeping reconnect wait looks at the wall clock. A monotonic
/// timer does not run while the machine sleeps; the wall clock does.
const WALL_POLL: Duration = Duration::from_secs(5);
/// Spacing of published frames: 40 a second, under the primary's 50/s bucket.
const PUBLISH_SPACING: Duration = Duration::from_millis(25);
/// A single-answer routed read's local connection is dropped after this long.
const ROUTED_TTL: Duration = Duration::from_secs(10);
/// How often a live routed attach is checked again against the registry and
/// the sensitive tags, even when the session is idle.
const ATTACH_RECHECK: Duration = Duration::from_secs(1);
/// A pending `DeviceList` waits this long for its answer.
const LIST_TTL: Duration = Duration::from_secs(10);
/// Most frames kept to replay on reconnect.
const MAX_CACHED: usize = 512;
/// Frames queued for the socket while connected: published state, and
/// verbs and routed replies. Publishing is paced at 40/s, so a full queue
/// means the socket is stuck; a frame that does not fit is dropped (state
/// frames are re-sent on change and replayed on reconnect), never waited for.
const PUBLISH_QUEUE: usize = 1024;
const OUT_QUEUE: usize = 256;
/// Routed reads one uplink serves at once; a further one is refused.
const MAX_ROUTED: usize = 32;
/// The longest routed-request id accepted.
const MAX_ROUTED_ID: usize = 128;
/// How long a `DevicePairCancel` waits for room in a full uplink queue.
const CANCEL_WAIT: Duration = Duration::from_secs(10);
/// The wait before redialling after close 4002 (token replaced): short, but
/// never none, so a peer that keeps sending 4002 cannot spin the loop.
const TOKEN_REPLACED_WAIT: Duration = Duration::from_millis(250);
/// A session must have stayed up this long before the reconnect backoff resets.
const STABLE_AFTER: Duration = Duration::from_secs(30);

/// The refusal a verb gets when the effective level does not allow it, and
/// when the uplink is down.
pub const NOT_PERMITTED: &str = "not_permitted_on_this_mac";
pub const SERVER_UNREACHABLE: &str = "server_unreachable";

// ── the egress filter ─────────────────────────────────────────────────────────

/// Which focus tags belong to a PHI repo, and which tags are known at all.
///
/// The authority is the daemon's focus registry, read before every decision
/// (see [`PhiScope::refresh`]); the focus frames that pass through update it
/// too. A tag the registry does not hold cannot be classified, so a frame or a
/// routed read naming it is refused: this fails closed.
#[derive(Debug, Clone)]
pub struct PhiScope {
    repos: Vec<String>,
    /// Recent [`gitdir_of`] answers (see [`GitdirCache`]).
    gitdirs: Arc<Mutex<GitdirCache>>,
    /// Every tag in the registry, with the agent its focus runs.
    known: HashMap<String, String>,
    /// The subset whose project is a PHI repo.
    phi: HashSet<String>,
}

/// A repo or project name in comparable form (see [`crate::config::normalize_repo_name`]).
fn norm(name: &str) -> String {
    crate::config::normalize_repo_name(name)
}

impl PhiScope {
    /// The protected repositories this scope judges by, normalised.
    pub fn repos(&self) -> &[String] {
        &self.repos
    }

    pub fn new(repos: Vec<String>) -> Self {
        Self {
            repos: repos.iter().map(|r| norm(r)).collect(),
            gitdirs: Arc::default(),
            known: HashMap::new(),
            phi: HashSet::new(),
        }
    }

    /// Is this one name (a path component or a project name) a PHI repo, or a
    /// worktree or checkout named after one (`admin-portal-feat-x`)?
    pub fn name_is_phi(&self, name: &str) -> bool {
        let n = norm(name);
        self.repos
            .iter()
            .any(|r| n == *r || n.starts_with(&format!("{r}-")) || n.starts_with(&format!("{r}.")))
    }

    /// [`gitdir_of`], read again only when the `.git` file changed (see
    /// [`GitdirCache`]): the same few paths are looked up for every frame
    /// that passes, under the forwarder's lock.
    fn gitdir(&self, dir: &str) -> Option<String> {
        let id = GitFileId::of(dir)?;
        self.gitdirs
            .lock()
            .unwrap()
            .get_or_read(dir, &id, gitdir_of)
    }

    /// Any component of the path names a PHI repo: a worktree inside the repo,
    /// or a checkout beside it, is PHI too.
    pub fn path_is_phi(&self, path: &str) -> bool {
        path.split(['/', '\\'])
            .filter(|c| !c.is_empty())
            .any(|c| self.name_is_phi(c))
    }

    /// What is matched, plainly: a focus is PHI when its project path has a
    /// component naming a PHI repo (or a checkout or worktree named after
    /// one), its project name does, or its path is a git worktree whose
    /// `.git` file points into a PHI repo's `.git/worktrees/`. A checkout that
    /// is a PHI repo under another name, with no such pointer, is NOT matched:
    /// list it in `phi_repos` by that name.
    fn focus_is_phi(&self, meta: &crate::ipc::protocol::FocusMeta) -> bool {
        meta.project_path.as_deref().is_some_and(|p| {
            self.path_is_phi(p) || self.gitdir(p).is_some_and(|g| self.path_is_phi(&g))
        }) || meta
            .project_name
            .as_deref()
            .is_some_and(|n| self.name_is_phi(n))
    }

    /// Replace what is known with the registry's focuses.
    pub fn refresh(&mut self, focuses: &[crate::ipc::protocol::FocusMeta]) {
        self.known = focuses
            .iter()
            .map(|f| (f.tag.clone(), f.agent_name.clone()))
            .collect();
        self.phi = focuses
            .iter()
            .filter(|f| self.focus_is_phi(f))
            .map(|f| f.tag.clone())
            .collect();
    }

    /// Learn from a focus frame passing through.
    pub fn observe(&mut self, msg: &ServerMsg) {
        match msg {
            ServerMsg::FocusListResp { focuses, .. }
            | ServerMsg::FocusRegistryUpdated { focuses, .. } => self.refresh(focuses),
            ServerMsg::FocusCreated { meta, .. } => {
                self.known.insert(meta.tag.clone(), meta.agent_name.clone());
                if self.focus_is_phi(meta) {
                    self.phi.insert(meta.tag.clone());
                }
            }
            _ => {}
        }
    }

    /// May a frame or read about this tag leave? Only a tag the registry
    /// holds, and which is not PHI-scoped.
    pub fn is_known(&self, tag: &str) -> bool {
        self.known.contains_key(tag)
    }

    /// The agent the registry says `tag`'s focus runs; `None` for a tag it
    /// does not hold.
    pub fn agent_of(&self, tag: &str) -> Option<String> {
        self.known.get(tag).cloned()
    }

    /// The configured repo a focus is protected by, for the operator's state
    /// frame; `None` when it is not PHI-scoped. A name, never content.
    pub fn protected_repo(&self, meta: &crate::ipc::protocol::FocusMeta) -> Option<String> {
        if !self.meta_is_phi(meta) {
            return None;
        }
        let mut names: Vec<String> = Vec::new();
        if let Some(p) = &meta.project_path {
            names.extend(p.split(['/', '\\']).filter(|c| !c.is_empty()).map(norm));
            if let Some(g) = self.gitdir(p) {
                names.extend(g.split(['/', '\\']).filter(|c| !c.is_empty()).map(norm));
            }
        }
        names.extend(meta.project_name.iter().map(|n| norm(n)));
        self.repos
            .iter()
            .find(|r| {
                names.iter().any(|n| {
                    n == *r || n.starts_with(&format!("{r}-")) || n.starts_with(&format!("{r}."))
                })
            })
            .cloned()
            .or_else(|| Some("protected".to_string()))
    }

    /// Is this tag's focus PHI-scoped, by what the registry says? Unlike
    /// [`PhiScope::tag_is_shareable`] a tag the registry does not hold is not
    /// PHI here: this answers "is it known to be PHI", for stamping an author.
    pub fn tag_is_phi(&self, tag: &str) -> bool {
        self.phi.contains(tag)
    }

    pub fn tag_is_shareable(&self, tag: &str) -> bool {
        self.known.contains_key(tag) && !self.phi.contains(tag)
    }

    /// A Mother job is PHI by its repo, its plan path, its pull-request URL
    /// (host and path components), or the focus that queued it (its tag, or
    /// its name). A job queued from a focus the registry does not hold cannot
    /// be classified, so it is withheld too.
    fn job_is_phi(&self, job: &crate::mother::MotherJob) -> bool {
        let origin_phi = job.origin.as_ref().is_some_and(|o| {
            o.focus
                .as_deref()
                .is_some_and(|t| !self.known.contains_key(t) || self.phi.contains(t))
        });
        self.job_text_is_phi(job) || origin_phi
    }

    /// The registry-free half of [`PhiScope::job_is_phi`]: the job's repo, plan
    /// path, pull-request URL or the name of the focus that queued it. For a
    /// surface with no focus registry (the TV wall), which cannot tell whether
    /// a queuing focus's tag is known.
    pub(crate) fn job_text_is_phi(&self, job: &crate::mother::MotherJob) -> bool {
        self.path_is_phi(&job.repo)
            || job
                .plan_path
                .as_deref()
                .is_some_and(|p| self.path_is_phi(p))
            || job.pr_url.as_deref().is_some_and(|u| self.path_is_phi(u))
            || job
                .origin
                .as_ref()
                .and_then(|o| o.focus_name.as_deref())
                .is_some_and(|n| self.name_is_phi(n))
    }

    /// Is this focus PHI, by its tag in the registry or by its own fields?
    fn meta_is_phi(&self, meta: &crate::ipc::protocol::FocusMeta) -> bool {
        self.phi.contains(&meta.tag) || self.focus_is_phi(meta)
    }

    /// `msg` without its PHI-scoped or unclassifiable content; `None` when
    /// nothing is left. A `personal` satellite's PHI work is never sent at all
    /// (the primary only accepts a `personal` frame the network filter leaves
    /// unchanged, so a metadata-only version could not be delivered).
    pub fn strip(&self, msg: ServerMsg) -> Option<ServerMsg> {
        match msg {
            ServerMsg::MotherJobs { jobs, host } => Some(ServerMsg::MotherJobs {
                jobs: jobs.into_iter().filter(|j| !self.job_is_phi(j)).collect(),
                host,
            }),
            ServerMsg::FocusListResp { focuses, host } => Some(ServerMsg::FocusListResp {
                focuses: focuses
                    .into_iter()
                    .filter(|f| !self.meta_is_phi(f))
                    .collect(),
                host,
            }),
            ServerMsg::FocusRegistryUpdated { focuses, host } => {
                Some(ServerMsg::FocusRegistryUpdated {
                    focuses: focuses
                        .into_iter()
                        .filter(|f| !self.meta_is_phi(f))
                        .collect(),
                    host,
                })
            }
            ServerMsg::FocusCreated { meta, host } => {
                (!self.meta_is_phi(&meta)).then_some(ServerMsg::FocusCreated { meta, host })
            }
            ServerMsg::SessionListResp { sessions, host } => Some(ServerMsg::SessionListResp {
                sessions: sessions
                    .into_iter()
                    .filter(|s| self.tag_is_shareable(&s.tag))
                    .collect(),
                host,
            }),
            other => {
                // Pane content is as private as the stricter of its pane's
                // focus and its author's (T7): an author the registry does not
                // hold, or whose focus is PHI-scoped, keeps the frame home.
                if let ServerMsg::PaneContent {
                    author: Some(author),
                    ..
                } = &other
                {
                    if !self.tag_is_shareable(&author.tag) {
                        return None;
                    }
                }
                match server_msg_tag(&other) {
                    MsgTag::Tag(tag) if !self.tag_is_shareable(tag) => return None,
                    // A focus-scoped frame with no tag cannot be classified.
                    MsgTag::Missing => return None,
                    MsgTag::Tag(_) | MsgTag::Untagged => {}
                }
                // A working directory in the frame must itself be outside the
                // PHI scope, whatever tag the frame claims.
                let cwd = match &other {
                    ServerMsg::Activity(e) => e.cwd.as_deref(),
                    ServerMsg::TerminalState { terminal } => terminal.cwd.as_deref(),
                    _ => None,
                };
                if cwd.is_some_and(|c| {
                    self.path_is_phi(c) || self.gitdir(c).is_some_and(|g| self.path_is_phi(&g))
                }) {
                    return None;
                }
                Some(other)
            }
        }
    }
}

/// Most directories remembered; past it the cache starts over.
const GITDIR_CACHE_MAX: usize = 512;

/// One version of a worktree's `.git` file, as a stat sees it. The cache is
/// keyed on it, so a file that was rewritten or replaced is read again at
/// once: nothing here can go stale (a TTL would fail open for a worktree
/// whose pointer was written just after a first lookup).
#[derive(Debug, Clone, PartialEq, Eq)]
struct GitFileId {
    len: u64,
    modified: Option<std::time::SystemTime>,
    inode: Option<u64>,
    /// Status-change time (seconds, nanoseconds): it moves on every write,
    /// including one that keeps the length and, inside a coarse clock tick,
    /// the modification time.
    changed: Option<(i64, i64)>,
}

impl GitFileId {
    /// `None` unless `dir/.git` is a small regular file (what [`gitdir_of`]
    /// reads): a directory, or nothing, is not a worktree pointer.
    fn of(dir: &str) -> Option<Self> {
        let meta = std::fs::metadata(Path::new(dir).join(".git")).ok()?;
        if !meta.is_file() || meta.len() > 4096 {
            return None;
        }
        #[cfg(unix)]
        let (inode, changed) = {
            use std::os::unix::fs::MetadataExt;
            (Some(meta.ino()), Some((meta.ctime(), meta.ctime_nsec())))
        };
        #[cfg(not(unix))]
        let (inode, changed) = (None, None);
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            inode,
            changed,
        })
    }
}

/// The answers of [`gitdir_of`] by directory, each good for as long as the
/// `.git` file it was read from keeps its [`GitFileId`]. A lookup costs one
/// stat; the file is opened and read only when it changed.
#[derive(Debug, Default)]
struct GitdirCache {
    entries: HashMap<String, (GitFileId, Option<String>)>,
}

impl GitdirCache {
    /// The answer for `dir` whose `.git` file is `id`: the remembered one if
    /// it was read from that same version, else what `read` says (and it is
    /// remembered).
    fn get_or_read(
        &mut self,
        dir: &str,
        id: &GitFileId,
        read: impl FnOnce(&str) -> Option<String>,
    ) -> Option<String> {
        if let Some((seen, answer)) = self.entries.get(dir) {
            if seen == id {
                return answer.clone();
            }
        }
        let answer = read(dir);
        if self.entries.len() >= GITDIR_CACHE_MAX {
            self.entries.clear();
        }
        self.entries
            .insert(dir.to_string(), (id.clone(), answer.clone()));
        answer
    }
}

/// The `gitdir:` a git worktree's `.git` file points at, if `dir` is one.
fn gitdir_of(dir: &str) -> Option<String> {
    let meta = std::fs::metadata(Path::new(dir).join(".git")).ok()?;
    if !meta.is_file() || meta.len() > 4096 {
        return None;
    }
    let text = std::fs::read_to_string(Path::new(dir).join(".git")).ok()?;
    text.lines()
        .find_map(|l| l.strip_prefix("gitdir:"))
        .map(|g| g.trim().to_string())
}

/// Set the `host` field of a host-carrying frame. `None` when the variant has
/// no such field.
fn stamp_host(msg: ServerMsg, host: &str) -> Option<ServerMsg> {
    server_msg_host(&msg)?;
    let mut v = serde_json::to_value(&msg).ok()?;
    v.as_object_mut()?
        .insert("host".to_string(), serde_json::json!(host));
    serde_json::from_value(v).ok()
}

/// What a frame is retained under for replay on reconnect: the state
/// variants only (a stream such as `Activity` is not state).
fn cache_key(msg: &ServerMsg) -> Option<String> {
    let v = serde_json::to_value(msg).ok()?;
    let ty = v.get("type")?.as_str()?;
    match ty {
        "mother_jobs"
        | "mother_statusline"
        | "focus_registry_updated"
        | "perri_device_state"
        | "changes_device_state"
        | "device_sessions_card"
        | "perri_auto_status" => Some(ty.to_string()),
        // An open decision is retained by request id (until it resolves), so a
        // reconnect sends it again and a change of what may be said of it is
        // judged against the frame as the daemon broadcast it.
        "decision_request" => Some(format!(
            "{ty}:{}",
            v.get("request_id").and_then(|t| t.as_str()).unwrap_or("")
        )),
        "perri_state" | "session_state" | "session_bridge" | "approval_pending"
        | "tracker_summary" => Some(format!(
            "{ty}:{}",
            v.get("tag").and_then(|t| t.as_str()).unwrap_or("")
        )),
        _ => None,
    }
}

/// The length of `msg` on the wire as an [`UplinkFrame::Publish`], measured
/// through a reference (a queue can be megabytes; it is not copied to weigh it).
pub(crate) fn publish_frame_len(msg: &ServerMsg) -> usize {
    #[derive(serde::Serialize)]
    #[serde(tag = "uplink", rename = "publish")]
    struct PublishRef<'a> {
        msg: &'a ServerMsg,
    }
    serde_json::to_vec(&PublishRef { msg }).map_or(0, |b| b.len())
}

/// Everything the uplink applies to a frame before it leaves this machine.
pub struct Forwarder {
    host: String,
    egress: Egress,
    host_key: [u8; 32],
    tags: SensitiveTags,
    phi: PhiScope,
    publish_topics: Option<Vec<Topic>>,
    /// Answer routed transcript reads (`[uplink] share_transcripts`).
    share_transcripts: bool,
    /// The picture store and `[uplink] share_pictures`; `None` answers every
    /// Show `pictures_off` (agent visuals).
    visuals: Option<VisualAccess>,
    /// What was last said about bounding the job list, so a live frame and
    /// its hourly replay are logged once.
    jobs_cap: Mutex<JobsCapNotes>,
}

/// The last bounding of the `mother_jobs` frame that was logged.
#[derive(Default)]
struct JobsCapNotes {
    /// The last trim warned about: the jobs in, and whether text was cut and
    /// jobs reduced; `None` while the list fits. Not the number dropped: a
    /// trimmed list sits just under the budget, so a few bytes more or less
    /// in a live job can move it by one without anything worth saying.
    trim: Option<(usize, bool, bool)>,
    /// The job count of the last frame logged as over the primary's cap;
    /// `None` while it fits.
    over_cap: Option<usize>,
}

/// What a Show is answered from.
struct VisualAccess {
    share_pictures: bool,
    store: Arc<crate::visuals::store::VisualStore>,
}

/// What a satellite needs to show pictures (agent visuals): handed to the
/// uplink by `Server::set_uplink_visuals`.
#[derive(Clone)]
pub struct UplinkVisuals {
    /// Raised while the primary's latest Welcome lists `agent_visuals_v1` and
    /// the uplink is up; the picture tool refuses `primary_not_ready` otherwise.
    pub primary_shows_visuals: Arc<std::sync::atomic::AtomicBool>,
    pub store: Arc<crate::visuals::store::VisualStore>,
    /// `[uplink] share_pictures`.
    pub share_pictures: bool,
}

/// What `Forwarder::visual_plan` decided about a Show.
pub(super) enum VisualPlan {
    /// No answer at all (a host that answers nothing).
    Silent,
    /// Answered without touching the store.
    Answer(Box<ServerMsg>),
    /// Read the picture of `real_tag` from the store (blocking I/O).
    Lookup {
        store: Arc<crate::visuals::store::VisualStore>,
        real_tag: String,
    },
}

/// Lowers the C1 flag whenever a session ends, however it ends.
struct VisualsFlagGuard(Option<Arc<std::sync::atomic::AtomicBool>>);

impl VisualsFlagGuard {
    fn new(visuals: Option<&UplinkVisuals>) -> Self {
        let flag = visuals.map(|v| Arc::clone(&v.primary_shows_visuals));
        if let Some(f) = &flag {
            f.store(false, Ordering::SeqCst);
        }
        Self(flag)
    }

    fn raise(&self) {
        if let Some(f) = &self.0 {
            f.store(true, Ordering::SeqCst);
        }
    }
}

impl Drop for VisualsFlagGuard {
    fn drop(&mut self) {
        if let Some(f) = &self.0 {
            f.store(false, Ordering::SeqCst);
        }
    }
}

impl Forwarder {
    pub fn new(
        host: String,
        egress: Egress,
        host_key: [u8; 32],
        tags: SensitiveTags,
        phi_repos: Vec<String>,
        publish_topics: Option<Vec<Topic>>,
    ) -> Self {
        Self {
            host,
            egress,
            host_key,
            tags,
            phi: PhiScope::new(phi_repos),
            publish_topics,
            share_transcripts: true,
            visuals: None,
            jobs_cap: Mutex::default(),
        }
    }

    /// Give the forwarder what it answers a Show from (`[uplink] share_pictures`
    /// and the store). Without it every Show is `pictures_off`.
    pub fn with_visuals(
        mut self,
        share_pictures: bool,
        store: Arc<crate::visuals::store::VisualStore>,
    ) -> Self {
        self.visuals = Some(VisualAccess {
            share_pictures,
            store,
        });
        self
    }

    /// The registry a forwarder on a host of `egress` judges sessions by: what
    /// the owner's devices may see on a personal host, the raw registry on a
    /// work host (nothing about a sensitive focus leaves it, whatever the
    /// sharing setting says).
    pub fn registry_for(egress: Egress, sensitive: &SensitiveTags) -> SensitiveTags {
        match egress {
            Egress::Work => sensitive.clone(),
            Egress::Personal => sensitive.for_devices(),
        }
    }

    /// Set `[uplink] share_transcripts` (the default is open).
    pub fn with_share_transcripts(mut self, share: bool) -> Self {
        self.share_transcripts = share;
        self
    }

    pub fn phi(&self) -> &PhiScope {
        &self.phi
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn tags(&self) -> &SensitiveTags {
        &self.tags
    }

    /// The frame to publish for a broadcast, or `None` to keep it home.
    ///
    /// In order: (1) only the host-carrying state variants (never an
    /// administrative, local-only or bookkeeping frame, so nothing
    /// administrative is ever echoed upward), and only topics in
    /// `publish_topics`; (2) a `work` host's frame is reduced to metadata
    /// (sensitive focuses and jobs removed first), a `personal` host's frame
    /// is what a network peer would be sent, without its PHI-repo content;
    /// (3) the host is stamped; and last, the primary's own ingest check, so
    /// nothing is sent that the primary would drop.
    pub fn publish(&mut self, msg: ServerMsg) -> Option<ServerMsg> {
        self.phi.observe(&msg);
        self.shape(msg)
    }

    /// [`Self::publish`] without learning from the frame: for a retained frame
    /// replayed later, which must be judged against the registry as it is now
    /// and must not overwrite it with what it said then.
    pub fn republish(&self, msg: ServerMsg) -> Option<ServerMsg> {
        self.shape(msg)
    }

    /// Built-in focuses (Teri, Fred, Huey, Mother, Perri, the picks session)
    /// are not sessions a device lists: the frames that list focuses or
    /// sessions lose them, and one that announces a built-in is dropped. Here,
    /// before the frame is stamped and checked, and **not** in `redact_frame`:
    /// the primary's ingest check runs that filter too, and would reject the
    /// whole list of an older satellite that still sends them.
    fn without_built_ins(msg: ServerMsg) -> Option<ServerMsg> {
        use crate::ipc::peer::is_builtin_focus as builtin;
        Some(match msg {
            ServerMsg::FocusListResp { mut focuses, host } => {
                focuses.retain(|f| !builtin(&f.tag, &f.agent_name));
                ServerMsg::FocusListResp { focuses, host }
            }
            ServerMsg::FocusRegistryUpdated { mut focuses, host } => {
                focuses.retain(|f| !builtin(&f.tag, &f.agent_name));
                ServerMsg::FocusRegistryUpdated { focuses, host }
            }
            ServerMsg::FocusCreated { meta, host } => {
                if builtin(&meta.tag, &meta.agent_name) {
                    return None;
                }
                ServerMsg::FocusCreated { meta, host }
            }
            ServerMsg::SessionListResp { mut sessions, host } => {
                sessions.retain(|s| !builtin(&s.tag, &s.agent_name));
                ServerMsg::SessionListResp { sessions, host }
            }
            other => other,
        })
    }

    fn shape(&self, msg: ServerMsg) -> Option<ServerMsg> {
        server_msg_host(&msg)?;
        let msg = Self::without_built_ins(msg)?;
        // The frames made for paired devices are not narrowed here: a Mac that
        // leaves the PR list out still says it is `off` (the publisher sends
        // no rows), and Perri's card has never followed `publish_topics`.
        let for_devices = matches!(
            msg,
            ServerMsg::PerriDeviceState { .. } | ServerMsg::ChangesDeviceState { .. }
        );
        if let Some(topics) = self.publish_topics.as_ref().filter(|_| !for_devices) {
            if !message_matches_topics(&msg, topics) {
                return None;
            }
        }
        let shaped = match self.egress {
            Egress::Work => redact_for_uplink_metadata(msg, &self.host_key, &self.tags)?,
            Egress::Personal => {
                let msg = self.phi.strip(msg)?;
                outbound_for_personal_host(msg, &self.tags)?
            }
        };
        let shaped = self.bound_jobs(shaped);
        let stamped = stamp_host(shaped, &self.host)?;
        let record = SatelliteRecord {
            name: self.host.clone(),
            egress: self.egress,
        };
        let out = ingest_from_satellite(&record, stamped, &self.tags).ok()?;
        self.check_jobs_frame_size(&out);
        Some(out)
    }

    /// A `mother_jobs` frame bounded to what the primary accepts
    /// ([`uplink_jobs_cap::bound_jobs`]), after the egress shaping so a PHI or
    /// sensitive job is gone before anything is weighed. A trim is warned about
    /// once per change of the jobs in and the last resorts reached (sizes, and
    /// with them the number dropped, move with every progress update). Any
    /// other frame is returned as it is.
    fn bound_jobs(&self, msg: ServerMsg) -> ServerMsg {
        let ServerMsg::MotherJobs { jobs, host } = msg else {
            return msg;
        };
        let (jobs, trim) = uplink_jobs_cap::bound_jobs(jobs, chrono::Utc::now(), JOBS_FRAME_BUDGET);
        let counts = trim
            .as_ref()
            .map(|t| (t.jobs_in, t.truncated > 0, t.minimized > 0));
        let mut notes = self.jobs_cap.lock().unwrap_or_else(|p| p.into_inner());
        if notes.trim != counts {
            if let Some(t) = &trim {
                warn!(
                    jobs_in = t.jobs_in,
                    jobs_out = t.jobs_out,
                    dropped = t.dropped,
                    truncated = t.truncated,
                    minimized = t.minimized,
                    bytes_before = t.bytes_before,
                    bytes_after = t.bytes_after,
                    budget = t.budget,
                    "uplink: the Mother queue is too big for the primary; sending it trimmed"
                );
            }
            notes.trim = counts;
        }
        ServerMsg::MotherJobs { jobs, host }
    }

    /// Log, once per change, a `mother_jobs` frame that is still over the
    /// primary's cap after bounding (more live jobs than fit even reduced): the
    /// primary will drop it.
    fn check_jobs_frame_size(&self, msg: &ServerMsg) {
        let ServerMsg::MotherJobs { jobs, .. } = msg else {
            return;
        };
        let bytes = publish_frame_len(msg);
        let over = (bytes > PRIMARY_PUBLISH_CAP).then_some(jobs.len());
        let mut notes = self.jobs_cap.lock().unwrap_or_else(|p| p.into_inner());
        if notes.over_cap != over {
            if over.is_some() {
                error!(
                    jobs = jobs.len(),
                    bytes,
                    cap = PRIMARY_PUBLISH_CAP,
                    "uplink: the Mother queue is still over the primary's size cap after trimming; the primary will drop it"
                );
            }
            notes.over_cap = over;
        }
    }

    /// The frame to send as the answer to a routed read, or `None`. Only a
    /// `personal` host answers routed reads.
    pub fn reply(&self, msg: ServerMsg) -> Option<ServerMsg> {
        if self.egress != Egress::Personal {
            return None;
        }
        let msg = Self::without_built_ins(msg)?;
        let msg = self.phi.strip(msg)?;
        // A routed attach is a chat: no pane content.
        if matches!(msg, ServerMsg::PaneContent { .. }) {
            return None;
        }
        let msg = outbound(PeerTrust::Routed, msg, &self.tags)?;
        // Transcripts: redacted, capped and bounded (what the primary checks).
        let transcript_tag = match &msg {
            ServerMsg::SessionTurns { tag, .. }
            | ServerMsg::SessionTurnDelta { tag, .. }
            | ServerMsg::SessionTurnOrigin { tag, .. } => Some(tag.clone()),
            _ => None,
        };
        let msg = if server_msg_host(&msg).is_some() {
            stamp_host(msg, &self.host)?
        } else {
            msg
        };
        // The same trimming the primary's filter applies for a paired device.
        let msg = chat_safe::for_device(msg);
        // The Act tier's attach frames are held to the same trimming: one that
        // `chat_safe` would still change is withheld, never sent.
        if matches!(
            msg,
            ServerMsg::SessionApprovalStall { .. } | ServerMsg::SessionQuestionState { .. }
        ) && !is_chat_safe(&msg, &self.host)
        {
            return None;
        }
        // The primary drops a transcript frame `chat_safe` would still change.
        // Never send one: say the phone's copy must start over instead.
        if let Some(tag) = transcript_tag {
            if !is_chat_safe(&msg, &self.host) {
                return self.attach_refusal(&tag, AttachRefusal::Resync);
            }
        }
        // What the primary will accept: unchanged by the network filter.
        let after = outbound_for_personal_host(msg.clone(), &self.tags)?;
        (serde_json::to_value(&after).ok()? == serde_json::to_value(&msg).ok()?).then_some(msg)
    }

    /// The refusal a routed attach is answered with. It carries only the tag
    /// the requester sent and a fixed reason, so it needs no PHI or sensitive
    /// filtering (and could not pass it: the focus it names is the one being
    /// refused). `None` on a host that answers no routed reads.
    pub fn attach_refusal(&self, tag: &str, reason: AttachRefusal) -> Option<ServerMsg> {
        self.attach_refusal_kept(tag, reason, None)
    }

    fn attach_refusal_kept(
        &self,
        tag: &str,
        reason: AttachRefusal,
        kept: Option<KeptWire>,
    ) -> Option<ServerMsg> {
        (self.egress == Egress::Personal).then(|| ServerMsg::SessionAttachRefused {
            tag: tag.to_string(),
            host: Some(self.host.clone()),
            reason,
            kept,
        })
    }

    /// The real tag whose published form is `requested`. A personal host
    /// publishes its tags as they are; a work host publishes
    /// [`pseudonymous_tag`]s, which a device signs, so the real tag is the
    /// live one (of `live`) that hashes to it. `None`: no live tag does.
    pub(crate) fn real_tag_of<'a>(
        &self,
        requested: &str,
        mut live: impl Iterator<Item = &'a str>,
    ) -> Option<String> {
        match self.egress {
            Egress::Personal => Some(requested.to_string()),
            Egress::Work => live
                .find(|t| pseudonymous_tag(&self.host_key, t) == requested)
                .map(str::to_string),
        }
    }

    /// Is this a `personal` host (the only kind that answers a routed read or
    /// sees a device's approve)?
    pub fn is_personal(&self) -> bool {
        self.egress == Egress::Personal
    }

    /// Is `tag`'s session steered by an unauthenticated network peer?
    pub fn is_network_driven(&self, tag: &str) -> bool {
        self.tags.is_network_driven(tag)
    }

    /// The one frame a card travels in: stamped with this host and held to
    /// `card_safe` (nothing the chat redactor would change; the card is never
    /// rewritten in transit, which would break its digest). The generic
    /// [`Self::reply`] never carries a card: `may_receive` withholds it.
    pub fn card_reply(&self, msg: ServerMsg) -> Option<ServerMsg> {
        let ServerMsg::SessionApprovalCard { tag, card, .. } = msg else {
            return None;
        };
        if !self.is_personal()
            || !self.attach_allowed(&tag)
            || !crate::approvals::device::card_safe(&card)
        {
            return None;
        }
        Some(ServerMsg::SessionApprovalCard {
            tag,
            host: Some(self.host.clone()),
            card,
        })
    }

    /// The one frame a Show's answer travels in: a `visual_data` or
    /// `visual_unavailable`, stamped with this host. The generic [`Self::reply`]
    /// never carries one (`may_receive` withholds both). Personal hosts only.
    pub fn visual_reply(&self, msg: ServerMsg) -> Option<ServerMsg> {
        if !self.is_personal() {
            return None;
        }
        match msg {
            ServerMsg::VisualData {
                tag,
                visual_id,
                show_id,
                media_type,
                width,
                height,
                data,
                ..
            } => Some(ServerMsg::VisualData {
                host: Some(self.host.clone()),
                tag,
                visual_id,
                show_id,
                media_type,
                width,
                height,
                data,
            }),
            ServerMsg::VisualUnavailable {
                tag,
                visual_id,
                show_id,
                reason,
                ..
            } => Some(ServerMsg::VisualUnavailable {
                host: Some(self.host.clone()),
                tag,
                visual_id,
                show_id,
                reason,
            }),
            _ => None,
        }
    }

    /// What a Show of `visual_id` in focus `tag` comes to, in order: a work
    /// host answers nothing; a focus a device may not read (shareable, not
    /// kept, not PHI, not built-in, transcripts on) is `kept`; `[uplink]
    /// share_pictures = false` is `pictures_off`; otherwise the store is read.
    pub(super) fn visual_plan(&self, tag: &str, visual_id: &str, show_id: &str) -> VisualPlan {
        use crate::ipc::visual_wire::VisualUnavailableReason as Why;
        if !self.is_personal() {
            return VisualPlan::Silent;
        }
        let no = |reason| {
            VisualPlan::Answer(Box::new(ServerMsg::VisualUnavailable {
                host: Some(self.host.clone()),
                tag: tag.to_string(),
                visual_id: visual_id.to_string(),
                show_id: show_id.to_string(),
                reason,
            }))
        };
        let Ok(real_tag) = self.read_decision(tag) else {
            return no(Why::Kept);
        };
        match &self.visuals {
            Some(v) if v.share_pictures => VisualPlan::Lookup {
                store: Arc::clone(&v.store),
                real_tag,
            },
            _ => no(Why::PicturesOff),
        }
    }

    /// [`Self::visual_plan`] run to its end: the frame a Show is answered with
    /// (blocking: it reads the store).
    pub fn visual_answer(&self, tag: &str, visual_id: &str, show_id: &str) -> Option<ServerMsg> {
        match self.visual_plan(tag, visual_id, show_id) {
            VisualPlan::Silent => None,
            VisualPlan::Answer(msg) => Some(*msg),
            VisualPlan::Lookup { store, real_tag } => Some(visual_from_store(
                &self.host, &store, &real_tag, tag, visual_id, show_id,
            )),
        }
    }

    /// The refusal for a routed attach of `tag` that [`Self::attach_allowed`]
    /// said no to: `stays_on_host`, with why when a device may be told. A
    /// protected repo or a built-in gets none.
    ///
    /// A held session is published under an opaque id, and that is the tag a
    /// device attaches with: an id this host issued is mapped back to its tag
    /// to decide, and the refusal still names only the id the device sent. An
    /// id it never issued is an unknown tag, told nothing.
    pub fn stays_on_host_refusal(&self, requested: &str) -> Option<ServerMsg> {
        let kept = self.read_decision(requested).err().and_then(|r| r.kept);
        self.attach_refusal_kept(requested, AttachRefusal::StaysOnHost, kept)
    }

    /// May a transcript of `tag` be served right now? Not when this host does
    /// not share transcripts, and not for an unknown or PHI-scoped focus, a
    /// built-in (by its tag or the agent it runs) or a held one.
    pub fn attach_allowed(&self, tag: &str) -> bool {
        self.read_decision(tag).is_ok()
    }

    /// The one decision a device's read is held to, with this host's
    /// `[uplink]` settings (see [`crate::ipc::device_read`]).
    fn read_decision(
        &self,
        requested: &str,
    ) -> Result<String, crate::ipc::device_read::ReadRefusal> {
        use crate::ipc::device_read::{device_read_decision, ReadHost};
        device_read_decision(
            &self.tags,
            ReadHost::Satellite {
                phi: &self.phi,
                share_transcripts: self.share_transcripts,
            },
            &|tag| self.phi.agent_of(tag),
            requested,
        )
    }

    /// Re-read the daemon's focus registry (the authority on which tag is
    /// which repo's).
    pub fn refresh_registry(&mut self, focuses: &[crate::ipc::protocol::FocusMeta]) {
        self.phi.refresh(focuses);
    }

    /// May a routed request name this tag? A PHI-scoped or unknown focus is
    /// refused.
    pub fn request_allowed(&self, msg: &ClientMsg) -> bool {
        let tag = match msg {
            ClientMsg::SessionModelGet { tag, .. }
            | ClientMsg::ActivitySnapshotRequest { tag, .. }
            | ClientMsg::SessionAttach { tag, .. }
            | ClientMsg::SessionDetach { tag, .. }
            | ClientMsg::VisualShow { tag, .. } => Some(tag.as_str()),
            _ => None,
        };
        tag.is_none_or(|t| self.phi.tag_is_shareable(t))
    }
}

/// Is `msg` one of the six reads (or a Show) the primary may route to a satellite?
fn is_routable_read(msg: &ClientMsg) -> bool {
    matches!(
        msg,
        ClientMsg::SessionList { .. }
            | ClientMsg::FocusList { .. }
            | ClientMsg::SessionModelGet { .. }
            | ClientMsg::ActivitySnapshotRequest { .. }
            | ClientMsg::SessionAttach { .. }
            | ClientMsg::SessionDetach { .. }
            | ClientMsg::VisualShow { .. }
    )
}

/// The answer to a Show from the store: the picture as it was stored, or
/// `expired` when this Mac no longer holds it for `real_tag` (blocking).
fn visual_from_store(
    host: &str,
    store: &crate::visuals::store::VisualStore,
    real_tag: &str,
    tag: &str,
    visual_id: &str,
    show_id: &str,
) -> ServerMsg {
    use crate::ipc::act::images::ImageMediaType;
    use base64::Engine;
    let Some((meta, bytes)) = store.get_for(real_tag, visual_id) else {
        return ServerMsg::VisualUnavailable {
            host: Some(host.to_string()),
            tag: tag.to_string(),
            visual_id: visual_id.to_string(),
            show_id: show_id.to_string(),
            reason: crate::ipc::visual_wire::VisualUnavailableReason::Expired,
        };
    };
    ServerMsg::VisualData {
        host: Some(host.to_string()),
        tag: tag.to_string(),
        visual_id: visual_id.to_string(),
        show_id: show_id.to_string(),
        media_type: if meta.media_type == ImageMediaType::Png.as_str() {
            ImageMediaType::Png
        } else {
            ImageMediaType::Jpeg
        },
        width: meta.width,
        height: meta.height,
        data: base64::engine::general_purpose::STANDARD.encode(&bytes),
    }
}

// ── the tag key ───────────────────────────────────────────────────────────────

/// Load the satellite's random HMAC key for pseudonymous tags, creating it
/// (mode 0600) the first time. It never falls back to a default: with no key
/// the uplink does not publish. A key file at any other mode, or that is not
/// 32 bytes, is refused (it is never regenerated: this process did not create
/// it, and replacing it would silently change every pseudonymous tag).
pub fn load_or_create_tag_key(path: &Path) -> std::io::Result<[u8; 32]> {
    use std::io::Write;
    if path.exists() {
        return read_tag_key(path);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut key = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut key);
    // Written whole under a temporary name, then linked into place, so the key
    // file is never visible empty or partial, and never replaces another.
    let mut tmp_name = path.as_os_str().to_owned();
    tmp_name.push(format!(".tmp{}", std::process::id()));
    let tmp = std::path::PathBuf::from(tmp_name);
    let _ = std::fs::remove_file(&tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp)?;
    let written = f.write_all(&key).and_then(|_| f.sync_all());
    drop(f);
    let linked = written.and_then(|_| std::fs::hard_link(&tmp, path));
    let _ = std::fs::remove_file(&tmp);
    match linked {
        Ok(()) => Ok(key),
        // Another start created it first.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => read_tag_key(path),
        Err(e) => Err(e),
    }
}

fn read_tag_key(path: &Path) -> std::io::Result<[u8; 32]> {
    require_private(path, "uplink tag key")?;
    let bytes = std::fs::read(path)?;
    <[u8; 32]>::try_from(bytes.as_slice()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "the uplink tag key {} is not 32 bytes ({}); remove it by hand to make a new one",
                path.display(),
                bytes.len()
            ),
        )
    })
}

/// Refuse a secret file that is not exactly mode 0600.
fn require_private(path: &Path, what: &str) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path)?.permissions().mode() & 0o777;
        if mode != 0o600 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "the {what} {} has mode {mode:o}, not 600; run `chmod 600 {}`",
                    path.display(),
                    path.display()
                ),
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = (path, what);
    Ok(())
}

// ── the device-admin relay ────────────────────────────────────────────────────

type LocalTx = mpsc::UnboundedSender<ServerMsg>;

struct RelayedRequest {
    conn_key: String,
    original_id: String,
    tx: LocalTx,
    /// For a relayed `DevicePairCancel`: the pairing it cancels. The primary
    /// answers a cancel with the pairing's outcome, not under the request id.
    cancel_of: Option<String>,
    /// A `DeviceSetTier`: answered by the next `Devices` frame on success.
    is_tier: bool,
}

#[derive(Default)]
struct RelayState {
    up: Option<mpsc::Sender<UplinkFrame>>,
    next_request: u64,
    /// Relayed verbs awaiting their answer, by the id sent upward.
    requests: HashMap<String, RelayedRequest>,
    /// Open pairings, by pairing id: who asked.
    pairings: HashMap<String, (String, LocalTx)>,
    /// Local clients waiting for a `DeviceList` answer.
    lists: VecDeque<(Instant, String, LocalTx)>,
    /// Local clients following the device list.
    subscribers: HashMap<String, LocalTx>,
    /// The effective level (narrowed locally) and where to pair from.
    level: Option<(SatelliteAdmin, Vec<String>)>,
    devices: Option<ServerMsg>,
}

/// Send a `DevicePairCancel` upward so a full queue cannot lose it: a lost
/// cancel leaves the code open on the primary until it expires. When the queue
/// has no room the send waits for some, up to [`CANCEL_WAIT`], on a task of its
/// own (the caller holds a lock and cannot wait). A closed queue means the
/// uplink is gone, and the primary ends the connection's pairings itself.
fn send_cancel(up: &mpsc::Sender<UplinkFrame>, frame: UplinkFrame) {
    let Err(mpsc::error::TrySendError::Full(frame)) = up.try_send(frame) else {
        return;
    };
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        note_dropped("a pairing cancel (the uplink's queue is full)");
        return;
    };
    let up = up.clone();
    runtime.spawn(async move {
        if tokio::time::timeout(CANCEL_WAIT, up.send(frame))
            .await
            .is_err()
        {
            note_dropped("a pairing cancel (the uplink's queue stayed full)");
        }
    });
}

/// Forwards the device-admin verbs of this satellite's local clients to the
/// primary, answers each to the client that asked, and tells local `devices`
/// subscribers their level. It holds no registry and executes nothing.
pub struct UplinkRelay {
    local: SatelliteAdmin,
    state: Mutex<RelayState>,
    /// This satellite's device acceptances (see `ipc::act::acceptances`).
    /// Lock order: `state`, then this.
    acceptances: Mutex<Acceptances>,
    /// Runs the device actions the primary forwards (see `ipc::act::executor`).
    executor: std::sync::OnceLock<Arc<ActExecutor>>,
    /// The "Approvals from devices" switch (off until the daemon configures it).
    approvals: Mutex<Arc<super::device_approvals::DeviceApprovalsSwitch>>,
    /// The "Decisions from devices" switch (off until the daemon configures it).
    decisions: Mutex<Arc<super::device_decisions::DeviceDecisionsSwitch>>,
    /// The "Perri from devices" switch (off until the daemon configures it).
    perri: Mutex<Arc<super::device_perri::DevicePerriSwitch>>,
    /// The "New sessions from devices" switch (off until the daemon configures it).
    sessions: Mutex<Arc<super::device_sessions::DeviceSessionsSwitch>>,
    /// This Mac's part of Changes: its frame and the primary's routed lease.
    changes: std::sync::OnceLock<Arc<super::changes_device::ChangesCell>>,
    /// Perri's headless run (and through it her decisions), when this Mac has
    /// Perri wired.
    perri_runner: std::sync::OnceLock<Arc<crate::perri_run::PerriRunner>>,
    /// This Mac's auto mode (the status card, and a device's arm and off).
    perri_auto: std::sync::OnceLock<Arc<crate::perri_auto::PerriAuto>>,
    /// This Mac's raw sensitive-tag registry, for Perri's focus (unset: Perri
    /// from devices stays closed).
    perri_tags: std::sync::OnceLock<SensitiveTags>,
    /// What the uplink publishes under, for the operator's sharing state.
    facts: std::sync::OnceLock<UplinkFacts>,
    /// Which approval cards each device's attach holds, and since when (see
    /// [`CardOffers`]).
    offers: Mutex<HashMap<(String, String), HashMap<u64, CardOffers>>>,
    /// The number of the next attach that asked for cards.
    attach_seq: std::sync::atomic::AtomicU64,
    /// Cards the forwarder withheld from an attach (never their content).
    cards_withheld: std::sync::atomic::AtomicU64,
    /// How the link to the primary is secured, for the local Mac (`None`
    /// until the uplink starts).
    link: Mutex<Option<LinkSecurity>>,
    /// The one fallback to the previous token (after `uplink secure`) was
    /// tried in this run.
    previous_tried: std::sync::atomic::AtomicBool,
}

/// The link's security as the local Mac is told it
/// ([`ServerMsg::UplinkSecurityState`]).
#[derive(Debug, Clone, PartialEq, Eq)]
struct LinkSecurity {
    host: String,
    /// The operator's pin, when the transport is pinned: the only pin this
    /// satellite ever vouches for (in this frame and in relayed pairing links).
    pin: Option<String>,
    state: UplinkSecurity,
    /// The key a pinned handshake met instead (`KeyChanged` only).
    seen: Option<String>,
}

impl LinkSecurity {
    fn frame(&self) -> ServerMsg {
        ServerMsg::UplinkSecurityState {
            host: self.host.clone(),
            uplink_security: self.state,
            server_fingerprint: self
                .pin
                .as_deref()
                .and_then(crate::ipc::tls::fingerprint_of_pin),
            seen_fingerprint: self.seen.clone(),
        }
    }
}

/// The reason a satellite gives its local client when the primary's pairing
/// link fails [`relayed_pair_link`]: the Mac shows its "couldn't make a
/// pairing code" state, never a doctored link.
pub const PAIR_LINK_REFUSED: &str = "pairing_link_refused";

/// The one pairing link a satellite relays to its local Mac, REBUILT from the
/// primary's `server_url` (never filtered): `v`, `host`, `port`, `code` in that
/// order, plus `fp=` with this satellite's own pin (without `sha256/`) when
/// its uplink is pinned. `None` (the link is dropped) unless the input is
/// exactly `nostromo://pair?…` with no fragment, every parameter name and value
/// percent-decodes cleanly, no name repeats, every name is one of the four
/// (or `fp`, which only a pinned satellite ignores: on an unpinned link a name
/// that decodes to `fp` drops the link), the values are valid (`v` is `1`; a
/// host of letters, digits and `-._:[]`; a port 1-65535; six digits that equal
/// `code`, the frame's own code).
fn relayed_pair_link(server_url: &str, code: &str, pin: Option<&str>) -> Option<String> {
    let query = server_url.strip_prefix("nostromo://pair?")?;
    if query.contains('#') {
        return None;
    }
    let mut seen: Vec<String> = Vec::new();
    let (mut v, mut host, mut port, mut link_code) = (None, None, None, None);
    for param in query.split('&') {
        let (name, value) = param.split_once('=')?;
        let (name, value) = (percent_decode(name)?, percent_decode(value)?);
        if seen.contains(&name) {
            return None;
        }
        seen.push(name.clone());
        match name.as_str() {
            "v" => v = Some(value),
            "host" => host = Some(value),
            "port" => port = Some(value),
            "code" => link_code = Some(value),
            "fp" if pin.is_some() => {}
            _ => return None,
        }
    }
    let host = host.filter(|h| {
        !h.is_empty()
            && h.len() <= 253
            && h.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-._:[]".contains(c))
    })?;
    let port = port
        .filter(|p| !p.is_empty() && p.len() <= 5 && p.chars().all(|c| c.is_ascii_digit()))?
        .parse::<u16>()
        .ok()
        .filter(|p| *p >= 1)?;
    let link_code =
        link_code.filter(|c| c.len() == 6 && c.chars().all(|c| c.is_ascii_digit()) && c == code)?;
    if v.as_deref() != Some("1") {
        return None;
    }
    let mut link = format!("nostromo://pair?v=1&host={host}&port={port}&code={link_code}");
    if let Some(pin) = pin {
        link.push_str("&fp=");
        link.push_str(pin.trim_start_matches("sha256/"));
    }
    Some(link)
}

/// `s` with its `%XX` escapes decoded; `None` for a broken escape or bytes
/// that are not UTF-8. A `+` stays a `+` (the phone's `URLComponents` reads
/// it so).
fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3)?;
            if !hex.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            out.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// What one attach (its `attach` number) of a device holds on a focus (one
/// record per live attach; see [`UplinkRelay::card_offered_since`]): the
/// wall-clock ms (on the steady clock) from which the approvals gate for the
/// device has been open without a break, and the cards queued to it. A signed
/// Allow counts only if it was signed at or after `open_since`: not one signed
/// before the gate last opened, nor while the cards were withdrawn. The record
/// is dropped the moment the gate is seen closed (so the next look starts a
/// new one, at the reopening, and every card is offered again under it), and
/// when the attach ends. A card that only changes its preview counts keeps its
/// place.
struct CardOffers {
    open_since: u64,
    cards: std::collections::HashSet<String>,
}

/// The uplink's fixed settings, read by the sharing state frame.
#[derive(Debug, Clone)]
pub struct UplinkFacts {
    pub egress: Egress,
    pub share_transcripts: bool,
    /// The scope the forwarder uses (cloned from it), for the protected-repo
    /// blocker in the state frame.
    pub phi: PhiScope,
}

impl UplinkFacts {
    pub fn new(egress: Egress, share_transcripts: bool, phi_repos: Vec<String>) -> Self {
        Self {
            egress,
            share_transcripts,
            phi: PhiScope::new(phi_repos),
        }
    }
}

/// `FocusDevicePresence` for `tag`: the names of the devices present on it.
fn presence_frame(present: &HashMap<String, (String, String)>, tag: &str) -> ServerMsg {
    let devices: std::collections::BTreeSet<String> = present
        .values()
        .filter(|(t, _)| t == tag)
        .map(|(_, name)| name.clone())
        .collect();
    ServerMsg::FocusDevicePresence {
        tag: tag.to_string(),
        devices: devices.into_iter().collect(),
    }
}

/// The acceptance store, and the local operator-app connections that follow it.
/// `store` is `None` on a `work` satellite (it ignores a roster and never
/// reports) and when the file on disk could not be read.
#[derive(Default)]
struct Acceptances {
    store: Option<AcceptanceStore>,
    followers: HashMap<String, LocalTx>,
    /// The accepted Act devices attached to a focus, by routed attach id:
    /// `(tag, device name)`. Display only, never authorisation.
    present: HashMap<String, (String, String)>,
}

impl UplinkRelay {
    pub fn uplink_facts(&self) -> Option<&UplinkFacts> {
        self.facts.get()
    }

    pub fn set_uplink_facts(&self, facts: UplinkFacts) {
        let _ = self.facts.set(facts);
    }

    /// Is the uplink connected to the primary now?
    pub fn is_up(&self) -> bool {
        self.state.lock().unwrap().up.is_some()
    }

    /// Is any device accepted on this Mac (see `AcceptanceStore::any_accepted`)?
    pub fn any_device_accepted(&self) -> bool {
        self.acceptances
            .lock()
            .unwrap()
            .store
            .as_ref()
            .is_some_and(|s| s.any_accepted())
    }

    pub fn new(local: SatelliteAdmin) -> Arc<Self> {
        Arc::new(Self {
            facts: std::sync::OnceLock::new(),
            local,
            state: Mutex::new(RelayState::default()),
            acceptances: Mutex::new(Acceptances::default()),
            executor: std::sync::OnceLock::new(),
            approvals: Mutex::new(Arc::default()),
            decisions: Mutex::new(Arc::default()),
            perri: Mutex::new(Arc::default()),
            sessions: Mutex::new(Arc::default()),
            changes: std::sync::OnceLock::new(),
            perri_runner: std::sync::OnceLock::new(),
            perri_auto: std::sync::OnceLock::new(),
            perri_tags: std::sync::OnceLock::new(),
            offers: Mutex::new(HashMap::new()),
            attach_seq: std::sync::atomic::AtomicU64::new(0),
            cards_withheld: std::sync::atomic::AtomicU64::new(0),
            link: Mutex::new(None),
            previous_tried: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// The uplink starts: `host`, the operator's pin when the transport is
    /// pinned, and the state to show first.
    fn configure_link(&self, host: &str, pin: Option<String>, state: UplinkSecurity) {
        let link = LinkSecurity {
            host: host.to_string(),
            pin,
            state,
            seen: None,
        };
        *self.link.lock().unwrap() = Some(link.clone());
        let st = self.state.lock().unwrap();
        for tx in st.subscribers.values() {
            let _ = tx.send(link.frame());
        }
    }

    /// The link is now `state` (`seen`: the key met instead, for
    /// `KeyChanged`). Local `devices` followers are told on a change. Returns
    /// whether it changed.
    fn set_link_state(&self, state: UplinkSecurity, seen: Option<String>) -> bool {
        let frame = {
            let mut link = self.link.lock().unwrap();
            let Some(link) = link.as_mut() else {
                return false;
            };
            if link.state == state && link.seen == seen {
                return false;
            }
            link.state = state;
            link.seen = seen;
            link.frame()
        };
        let st = self.state.lock().unwrap();
        for tx in st.subscribers.values() {
            let _ = tx.send(frame.clone());
        }
        true
    }

    /// The link's state now (`None` before the uplink starts).
    fn link_state(&self) -> Option<UplinkSecurity> {
        self.link.lock().unwrap().as_ref().map(|l| l.state)
    }

    /// The pin this satellite vouches for: the operator's, on a pinned link.
    fn link_pin(&self) -> Option<String> {
        self.link
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|l| l.pin.clone())
    }

    /// Cards the forwarder withheld from a device's attach, for the life of
    /// each card (counted once per card; never what the card said).
    pub fn cards_withheld(&self) -> u64 {
        self.cards_withheld.load(Ordering::Relaxed)
    }

    /// The wall-clock ms at which `card_id` was offered to `device_id` on
    /// `tag`, on this Mac's steady clock (`None`: no live attach of the device
    /// holds it, so the device cannot have signed for it).
    ///
    /// A card counts if ANY live attach of the device holds it, and the
    /// EARLIEST `open_since` among those that do is used for the
    /// signed-before-open comparison. Earliest is right: the device has been
    /// entitled to hold the card since then without interruption. If the gate
    /// closed for the device in between, [`Self::withdraw_offers`] cleared every
    /// attach's record, so the earliest can never predate a withdrawal.
    pub(crate) fn card_offered_since(
        &self,
        tag: &str,
        device_id: &str,
        card_id: &str,
    ) -> Option<u64> {
        self.offers
            .lock()
            .unwrap()
            .get(&(tag.to_string(), device_id.to_string()))?
            .values()
            .filter(|e| e.cards.contains(card_id))
            .map(|e| e.open_since)
            .min()
    }

    /// Does attach `attach`'s own record hold `card_id`?
    fn attach_holds(&self, tag: &str, device_id: &str, attach: u64, card_id: &str) -> bool {
        self.offers
            .lock()
            .unwrap()
            .get(&(tag.to_string(), device_id.to_string()))
            .and_then(|m| m.get(&attach))
            .is_some_and(|e| e.cards.contains(card_id))
    }

    fn next_attach(&self) -> u64 {
        self.attach_seq.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn steady_now_ms(&self) -> u64 {
        self.executor
            .get()
            .map_or(0, |e| e.clock().steady_wall_ms())
    }

    /// The gate for `device_id` on `tag` is open as seen by attach `attach`:
    /// it gets its own record if it has none (another attach's is untouched).
    fn note_gate_open(&self, tag: &str, device_id: &str, attach: u64) {
        self.note_gate_open_at(tag, device_id, attach, self.steady_now_ms());
    }

    fn note_gate_open_at(&self, tag: &str, device_id: &str, attach: u64, now: u64) {
        self.offers
            .lock()
            .unwrap()
            .entry((tag.to_string(), device_id.to_string()))
            .or_default()
            .entry(attach)
            .or_insert_with(|| CardOffers::new(now));
    }

    /// `card_id` was queued to attach number `attach`.
    fn note_card_offered(&self, tag: &str, device_id: &str, attach: u64, card_id: &str) {
        self.note_gate_open(tag, device_id, attach);
        if let Some(entry) = self
            .offers
            .lock()
            .unwrap()
            .get_mut(&(tag.to_string(), device_id.to_string()))
            .and_then(|m| m.get_mut(&attach))
        {
            entry.cards.insert(card_id.to_string());
        }
    }

    /// Of the cards offered to attach `attach`, only `present` are still
    /// offered; the others are gone (their request ended).
    fn note_cards_present(
        &self,
        tag: &str,
        device_id: &str,
        attach: u64,
        present: &std::collections::HashSet<String>,
    ) {
        let mut offers = self.offers.lock().unwrap();
        if let Some(entry) = offers
            .get_mut(&(tag.to_string(), device_id.to_string()))
            .and_then(|m| m.get_mut(&attach))
        {
            entry.cards.retain(|id| present.contains(id));
        }
    }

    /// Whatever was offered to `device_id` on `tag` (to every attach) no longer
    /// counts: the gate was seen closed.
    fn withdraw_offers(&self, tag: &str, device_id: &str) {
        self.offers
            .lock()
            .unwrap()
            .remove(&(tag.to_string(), device_id.to_string()));
    }

    /// An attach ending removes only its own record.
    fn attach_ended(&self, tag: &str, device_id: &str, attach: u64) {
        let mut offers = self.offers.lock().unwrap();
        let key = (tag.to_string(), device_id.to_string());
        if let Some(m) = offers.get_mut(&key) {
            m.remove(&attach);
            if m.is_empty() {
                offers.remove(&key);
            }
        }
    }

    /// Use the daemon's own "Approvals from devices" switch.
    pub fn use_approvals_switch(
        &self,
        switch: Arc<super::device_approvals::DeviceApprovalsSwitch>,
    ) {
        *self.approvals.lock().unwrap() = switch;
    }

    /// Is the "Approvals from devices" switch on?
    pub fn approvals_enabled(&self) -> bool {
        self.approvals.lock().unwrap().enabled()
    }

    /// Use the daemon's own "Decisions from devices" switch.
    pub fn use_decisions_switch(
        &self,
        switch: Arc<super::device_decisions::DeviceDecisionsSwitch>,
    ) {
        *self.decisions.lock().unwrap() = switch;
    }

    /// Is the "Decisions from devices" switch on?
    pub fn decisions_enabled(&self) -> bool {
        self.decisions.lock().unwrap().enabled()
    }

    /// Use the daemon's own "Perri from devices" switch.
    pub fn use_perri_switch(&self, switch: Arc<super::device_perri::DevicePerriSwitch>) {
        *self.perri.lock().unwrap() = switch;
    }

    /// The "Perri from devices" switch.
    pub fn perri_switch(&self) -> Arc<super::device_perri::DevicePerriSwitch> {
        Arc::clone(&self.perri.lock().unwrap())
    }

    /// Is the "Perri from devices" switch on?
    pub fn perri_switch_enabled(&self) -> bool {
        self.perri.lock().unwrap().enabled()
    }

    /// Use the daemon's own "New sessions from devices" switch.
    pub fn use_sessions_switch(&self, switch: Arc<super::device_sessions::DeviceSessionsSwitch>) {
        *self.sessions.lock().unwrap() = switch;
    }

    pub(crate) fn use_changes(&self, changes: Arc<super::changes_device::ChangesCell>) {
        let _ = self.changes.set(changes);
    }

    fn changes(&self) -> Option<&Arc<super::changes_device::ChangesCell>> {
        self.changes.get()
    }

    /// The "New sessions from devices" switch.
    pub fn sessions_switch(&self) -> Arc<super::device_sessions::DeviceSessionsSwitch> {
        Arc::clone(&self.sessions.lock().unwrap())
    }

    /// Use this Mac's Perri run (once, at start-up).
    pub fn use_perri_runner(&self, runner: Arc<crate::perri_run::PerriRunner>) {
        let _ = self.perri_runner.set(runner);
    }

    /// Use this Mac's auto mode (once, at start-up).
    pub fn use_perri_auto(&self, auto: Arc<crate::perri_auto::PerriAuto>) {
        let _ = self.perri_auto.set(auto);
    }

    /// This Mac's auto mode, when Perri is wired here.
    pub fn perri_auto(&self) -> Option<&Arc<crate::perri_auto::PerriAuto>> {
        self.perri_auto.get()
    }

    /// This Mac's raw sensitive-tag registry (once, at start-up), which
    /// decides whether Perri's focus is closed to devices.
    pub fn use_perri_tags(&self, raw: SensitiveTags) {
        let _ = self.perri_tags.set(raw);
    }

    /// The raw registry [`Self::use_perri_tags`] gave, if any.
    pub fn perri_tags(&self) -> Option<&SensitiveTags> {
        self.perri_tags.get()
    }

    /// This Mac's Perri run, when Perri is wired here.
    pub fn perri_runner(&self) -> Option<Arc<crate::perri_run::PerriRunner>> {
        self.perri_runner.get().cloned()
    }

    /// Give a `personal` satellite its acceptance store. A `work` satellite
    /// gets none: it ignores the roster and never reports.
    pub fn enable_acceptances(&self, store: AcceptanceStore) {
        self.acceptances.lock().unwrap().store = Some(store);
    }

    /// Accept (or withdraw) a device on this Mac: persist, report up, and show
    /// the local operator apps. Effective at once.
    pub fn accept_device(
        &self,
        device_id: &str,
        key_id: &str,
        accept: bool,
    ) -> Result<(), &'static str> {
        let up = self.state.lock().unwrap().up.clone();
        let mut a = self.acceptances.lock().unwrap();
        let Some(store) = a.store.as_mut() else {
            return Err("not_available");
        };
        let now = chrono::Utc::now();
        let done = if accept {
            store.accept(device_id, key_id, &acceptances::accepted_by_label(), now)
        } else {
            store.withdraw(device_id, now)
        };
        // A failed save leaves the change in memory (like a revoke): report it anyway.
        let saved_in_memory = matches!(done, Ok(()) | Err(AcceptError::NotSaved));
        let report = store.report();
        let view = store.view(None);
        if saved_in_memory {
            for tx in a.followers.values() {
                let _ = tx.send(view.clone());
            }
        }
        // Sent before the lock is let go, like `on_roster`'s: a report overtaken
        // by an older one would leave the primary believing the older.
        if saved_in_memory {
            if let Some(up) = up {
                send_cancel(&up, UplinkFrame::Client { msg: report });
            }
        }
        drop(a);
        done.map_err(|e| e.reason())
    }

    /// What this satellite's operator app shows; the asking connection then
    /// follows later changes.
    pub fn acceptances_view(&self, request_id: Option<String>) -> ServerMsg {
        let a = self.acceptances.lock().unwrap();
        match &a.store {
            Some(store) => store.view(request_id),
            None => ServerMsg::DeviceActAcceptances {
                request_id,
                pending: vec![],
                accepted: vec![],
            },
        }
    }

    /// A local operator-app connection follows acceptance changes (and the
    /// per-focus switch and device presence, which it is sent as they are now).
    pub fn follow_acceptances(&self, conn_key: &str, tx: &LocalTx) {
        let mut a = self.acceptances.lock().unwrap();
        a.followers.insert(conn_key.to_string(), tx.clone());
        if let Some(store) = &a.store {
            let _ = tx.send(ServerMsg::FocusDeviceGates {
                closed: store.closed_tags(),
            });
        }
        for tag in a
            .present
            .values()
            .map(|(t, _)| t.clone())
            .collect::<std::collections::BTreeSet<_>>()
        {
            let _ = tx.send(presence_frame(&a.present, &tag));
        }
    }

    /// Does focus `tag` take device messages right now? (The Mac's per-focus
    /// switch; open unless switched off.)
    pub fn device_gate(&self, tag: &str) -> bool {
        self.acceptances
            .lock()
            .unwrap()
            .store
            .as_ref()
            .is_none_or(|s| s.device_gate(tag))
    }

    /// The Mac switches device messages on or off for `tag`: in effect at once,
    /// kept across a restart, and shown to the local operator apps. Answers the
    /// focuses now switched off.
    pub fn set_focus_gate(&self, tag: &str, open: bool) -> Result<Vec<String>, &'static str> {
        let mut a = self.acceptances.lock().unwrap();
        let Some(store) = a.store.as_mut() else {
            return Err("not_available");
        };
        // A failed save leaves the change in memory (like a withdrawal).
        let saved = store.set_focus_gate(tag, open);
        let closed = store.closed_tags();
        for tx in a.followers.values() {
            let _ = tx.send(ServerMsg::FocusDeviceGates {
                closed: closed.clone(),
            });
        }
        // A switch that could not be saved is in effect now but will not
        // survive a restart: say so, so the Mac does not show it as kept.
        match saved {
            Ok(()) => Ok(closed),
            Err(e) => Err(e.reason()),
        }
    }

    /// An accepted Act device attached to `tag` through routed attach `id`.
    fn device_present(&self, id: &str, tag: &str, device_name: &str) {
        let mut a = self.acceptances.lock().unwrap();
        a.present
            .insert(id.to_string(), (tag.to_string(), device_name.to_string()));
        let frame = presence_frame(&a.present, tag);
        a.followers.retain(|_, tx| tx.send(frame.clone()).is_ok());
    }

    /// Routed attach `id` ended: its device is no longer present.
    fn device_gone(&self, id: &str) {
        let mut a = self.acceptances.lock().unwrap();
        if let Some((tag, _)) = a.present.remove(id) {
            let frame = presence_frame(&a.present, &tag);
            a.followers.retain(|_, tx| tx.send(frame.clone()).is_ok());
        }
    }

    /// Whether `device_id` is accepted on this Mac now (see `AcceptanceStore::is_accepted`).
    pub fn is_accepted(&self, device_id: &str) -> Option<crate::ipc::act::AcceptedDevice> {
        self.acceptances
            .lock()
            .unwrap()
            .store
            .as_ref()
            .and_then(|s| s.is_accepted(device_id))
    }

    /// Where `device_id` stands for a signed action on this Mac. A satellite
    /// with no store (a `work` one, or an unreadable file) accepts no one.
    pub fn standing(&self, device_id: &str) -> acceptances::Standing {
        self.acceptances
            .lock()
            .unwrap()
            .store
            .as_ref()
            .map_or(acceptances::Standing::NotAccepted, |s| {
                s.standing(device_id)
            })
    }

    /// The key of a device this Mac knows, live or not (see
    /// `AcceptanceStore::known_key`).
    pub fn known_key(&self, device_id: &str) -> Option<crate::ipc::act::proof::PublicKey> {
        self.acceptances
            .lock()
            .unwrap()
            .store
            .as_ref()
            .and_then(|s| s.known_key(device_id))
    }

    /// The name this Mac knows a device by, for its activity log.
    pub fn device_name(&self, device_id: &str) -> Option<String> {
        self.acceptances
            .lock()
            .unwrap()
            .store
            .as_ref()
            .and_then(|s| s.device_name(device_id))
    }

    /// This satellite's device-action executor, once the uplink started.
    pub fn executor(&self) -> Option<&Arc<ActExecutor>> {
        self.executor.get()
    }

    /// The primary's roster: apply it, report what is accepted, show the apps.
    fn on_roster(&self, boot: &str, seq: u64, devices: Vec<crate::ipc::act::ActRosterEntry>) {
        let up = self.state.lock().unwrap().up.clone();
        let mut a = self.acceptances.lock().unwrap();
        let Some(store) = a.store.as_mut() else {
            return;
        };
        if let Err(refused) = store.apply_roster(boot, seq, &devices) {
            // Not applied: what is in force stays, and nothing is reported.
            tracing::warn!(
                seq,
                ?refused,
                "a stale or foreign device roster was refused"
            );
            return;
        }
        let report = store.report();
        let view = store.view(None);
        for tx in a.followers.values() {
            let _ = tx.send(view.clone());
        }
        // Before the lock is let go (see `accept_device`).
        if let Some(up) = up {
            send_cancel(&up, UplinkFrame::Client { msg: report });
        }
        drop(a);
    }

    /// The uplink is gone: nothing is accepted until the next roster.
    fn acceptances_down(&self) {
        let mut a = self.acceptances.lock().unwrap();
        let Some(store) = a.store.as_mut() else {
            return;
        };
        store.clear_roster();
        let view = store.view(None);
        for tx in a.followers.values() {
            let _ = tx.send(view.clone());
        }
    }

    /// The level a verb is judged at: what the primary granted, narrowed by
    /// the local config. Before the primary has said, the local narrowing
    /// alone (the primary still judges everything).
    fn effective(&self, st: &RelayState) -> SatelliteAdmin {
        st.level.as_ref().map_or(self.local, |(l, _)| *l)
    }

    fn allowed(level: SatelliteAdmin, msg: &ClientMsg) -> bool {
        match msg {
            ClientMsg::DeviceList { .. } => level.rank() >= SatelliteAdmin::ReadOnly.rank(),
            ClientMsg::DeviceRevoke { .. } | ClientMsg::DevicePairCancel { .. } => {
                level.rank() >= SatelliteAdmin::RevokeOnly.rank()
            }
            // Raising Act needs `full`; withdrawing narrows, so `revoke_only` may.
            ClientMsg::DeviceSetTier { tier, .. } => match tier {
                crate::ipc::act::ActTierChange::Act => level == SatelliteAdmin::Full,
                crate::ipc::act::ActTierChange::Watch => {
                    level.rank() >= SatelliteAdmin::RevokeOnly.rank()
                }
            },
            // A device code needs `full`; an enrolment is never made from a satellite.
            ClientMsg::DevicePairStart { satellite, .. } => {
                satellite.is_none() && level == SatelliteAdmin::Full
            }
            // Levels are changed on the primary only.
            _ => false,
        }
    }

    /// A local client sent a device-admin verb: send it up (with its own
    /// request id and origin), or answer it at once.
    pub fn relay_verb(&self, mut msg: ClientMsg, conn_key: &str, tx: &LocalTx) {
        let original_id = admin_request_id(&msg);
        let refuse = |reason: &str| {
            let _ = tx.send(ServerMsg::DeviceAdminError {
                request_id: original_id.clone(),
                reason: reason.to_string(),
            });
        };
        let mut st = self.state.lock().unwrap();
        if !Self::allowed(self.effective(&st), &msg) {
            return refuse(NOT_PERMITTED);
        }
        let Some(up) = st.up.clone() else {
            return refuse(SERVER_UNREACHABLE);
        };
        st.next_request += 1;
        let up_id = format!("s{}", st.next_request);
        match &mut msg {
            ClientMsg::DevicePairStart {
                request_id, origin, ..
            }
            | ClientMsg::DevicePairCancel {
                request_id, origin, ..
            } => {
                *request_id = up_id.clone();
                *origin = Some(conn_key.to_string());
            }
            ClientMsg::DeviceRevoke { request_id, .. }
            | ClientMsg::DeviceSetTier { request_id, .. } => *request_id = up_id.clone(),
            ClientMsg::DeviceList { .. } => {}
            _ => return refuse(NOT_PERMITTED),
        }
        let cancel_of = match &msg {
            ClientMsg::DevicePairCancel { pairing_id, .. } => Some(pairing_id.clone()),
            _ => None,
        };
        let is_tier = matches!(msg, ClientMsg::DeviceSetTier { .. });
        if matches!(msg, ClientMsg::DeviceList { .. }) {
            let now = Instant::now();
            st.lists
                .retain(|(t, _, _)| now.duration_since(*t) < LIST_TTL);
            st.lists.push_back((now, conn_key.to_string(), tx.clone()));
        } else {
            st.requests.insert(
                up_id,
                RelayedRequest {
                    conn_key: conn_key.to_string(),
                    original_id: original_id.clone(),
                    tx: tx.clone(),
                    cancel_of,
                    is_tier,
                },
            );
        }
        if up.try_send(UplinkFrame::Client { msg }).is_err() {
            // Down, or its queue is full: either way the verb did not leave.
            let sent = format!("s{}", st.next_request);
            st.requests.remove(&sent);
            drop(st);
            refuse(SERVER_UNREACHABLE);
        }
    }

    /// A local client now follows the device list: tell it the level and the
    /// latest list (when known).
    pub fn subscribe_devices(&self, conn_key: &str, tx: &LocalTx) {
        let link = self.link.lock().unwrap().as_ref().map(LinkSecurity::frame);
        let mut st = self.state.lock().unwrap();
        st.subscribers.insert(conn_key.to_string(), tx.clone());
        if let Some(frame) = link {
            let _ = tx.send(frame);
        }
        if let Some((level, pair_from)) = st.level.clone() {
            let _ = tx.send(ServerMsg::DeviceAdminLevel { level, pair_from });
        }
        if let Some(devices) = st.devices.clone() {
            let _ = tx.send(devices);
        }
    }

    /// A local client went away: it follows nothing, and a pairing it started
    /// is cancelled on the primary.
    pub fn drop_connection(&self, conn_key: &str) {
        self.acceptances.lock().unwrap().followers.remove(conn_key);
        let mut st = self.state.lock().unwrap();
        st.subscribers.remove(conn_key);
        st.lists.retain(|(_, k, _)| k != conn_key);
        st.requests.retain(|_, r| r.conn_key != conn_key);
        let owned: Vec<String> = st
            .pairings
            .iter()
            .filter(|(_, (k, _))| k == conn_key)
            .map(|(id, _)| id.clone())
            .collect();
        for pairing_id in owned {
            st.pairings.remove(&pairing_id);
            st.next_request += 1;
            let request_id = format!("s{}", st.next_request);
            if let Some(up) = &st.up {
                send_cancel(
                    up,
                    UplinkFrame::Client {
                        msg: ClientMsg::DevicePairCancel {
                            request_id,
                            pairing_id,
                            origin: Some(conn_key.to_string()),
                        },
                    },
                );
            }
        }
    }

    /// The uplink is connected (`Some`) or not (`None`). When it drops, every
    /// relayed open pairing is told `connection_lost`, every verb still
    /// waiting is answered `server_unreachable`, and every local `devices`
    /// follower gets an unsolicited `server_unreachable` (see below).
    pub fn set_up(&self, up: Option<mpsc::Sender<UplinkFrame>>) {
        if up.is_none() {
            self.acceptances_down();
        }
        let mut st = self.state.lock().unwrap();
        let connected = up.is_some();
        let was_up = std::mem::replace(&mut st.up, up).is_some();
        if connected {
            return;
        }
        // Local `devices` followers are told, with a frame every client
        // already knows: a `DeviceAdminError` under no request id. The Mac
        // reads `server_unreachable` from it whatever the id (it matches no
        // pending request) and probes again; the CLI waits for its own id and
        // ignores it. Only on the way down, not when the uplink never was up.
        if was_up {
            for tx in st.subscribers.values() {
                let _ = tx.send(ServerMsg::DeviceAdminError {
                    request_id: String::new(),
                    reason: SERVER_UNREACHABLE.to_string(),
                });
            }
        }
        for (pairing_id, (_, tx)) in st.pairings.drain().collect::<Vec<_>>() {
            let _ = tx.send(ServerMsg::DevicePairOutcome {
                pairing_id,
                outcome: crate::ipc::devices::PairOutcomeKind::ConnectionLost,
                name: None,
                kind: None,
                replaced: false,
            });
        }
        for (_, r) in st.requests.drain().collect::<Vec<_>>() {
            let _ = r.tx.send(ServerMsg::DeviceAdminError {
                request_id: r.original_id,
                reason: SERVER_UNREACHABLE.to_string(),
            });
        }
        st.lists.clear();
        // What the primary last said is stale until it says it again.
        st.level = None;
    }

    /// A frame the primary wrote to this uplink: deliver it to the one local
    /// client it answers (or to every `devices` follower).
    pub fn from_primary(&self, msg: ServerMsg) {
        if let ServerMsg::DeviceActRoster { boot, seq, devices } = msg {
            return self.on_roster(&boot, seq, devices);
        }
        // A refusal the primary made for an action addressed here: logged.
        if let ServerMsg::DeviceActAudit {
            device_id,
            tag,
            action_id,
            reason,
            ..
        } = &msg
        {
            if let Some(exec) = self.executor.get() {
                exec.audit(device_id, tag, action_id, *reason);
            }
            return;
        }
        // Read before `state`: the link's lock is never taken under it.
        let pin = self.link_pin();
        let mut st = self.state.lock().unwrap();
        match msg {
            ServerMsg::DevicePairing {
                request_id,
                pairing_id,
                code,
                server_url,
                expires_at,
                server_fingerprint: _,
            } => {
                // The key a local Mac shows (and puts in its QR) is this
                // satellite's own pin, the one the operator verified, whatever
                // the primary wrote; with no pin, none: a key injected on a
                // link nobody verified never reaches a phone. The link itself
                // is rebuilt from what it must hold, or dropped.
                let server_fingerprint =
                    pin.as_deref().and_then(crate::ipc::tls::fingerprint_of_pin);
                let Some(r) = st.requests.remove(&request_id) else {
                    return;
                };
                let Some(server_url) = relayed_pair_link(&server_url, &code, pin.as_deref()) else {
                    warn!(
                        event = "uplink.pair_link_refused",
                        "a pairing link from the primary was not relayed"
                    );
                    let _ = r.tx.send(ServerMsg::DeviceAdminError {
                        request_id: r.original_id,
                        reason: PAIR_LINK_REFUSED.to_string(),
                    });
                    st.next_request += 1;
                    let request_id = format!("s{}", st.next_request);
                    if let Some(up) = &st.up {
                        send_cancel(
                            up,
                            UplinkFrame::Client {
                                msg: ClientMsg::DevicePairCancel {
                                    request_id,
                                    pairing_id,
                                    origin: Some(r.conn_key),
                                },
                            },
                        );
                    }
                    return;
                };
                st.pairings
                    .insert(pairing_id.clone(), (r.conn_key, r.tx.clone()));
                let _ = r.tx.send(ServerMsg::DevicePairing {
                    request_id: r.original_id,
                    pairing_id,
                    code,
                    server_url,
                    expires_at,
                    server_fingerprint,
                });
            }
            ServerMsg::DevicePairOutcome {
                pairing_id,
                outcome,
                name,
                kind,
                replaced,
            } => {
                // The pairing ended, so a cancel aimed at it is answered.
                st.requests
                    .retain(|_, r| r.cancel_of.as_deref() != Some(pairing_id.as_str()));
                if let Some((_, tx)) = st.pairings.remove(&pairing_id) {
                    let _ = tx.send(ServerMsg::DevicePairOutcome {
                        pairing_id,
                        outcome,
                        name,
                        kind,
                        replaced,
                    });
                }
            }
            ServerMsg::DeviceRevoked {
                request_id,
                device_id,
                was_connected,
            } => {
                if let Some(r) = st.requests.remove(&request_id) {
                    let _ = r.tx.send(ServerMsg::DeviceRevoked {
                        request_id: r.original_id,
                        device_id,
                        was_connected,
                    });
                }
            }
            ServerMsg::DeviceAdminError { request_id, reason } => {
                if let Some(r) = st.requests.remove(&request_id) {
                    let _ = r.tx.send(ServerMsg::DeviceAdminError {
                        request_id: r.original_id,
                        reason,
                    });
                }
            }
            ServerMsg::Devices { devices, hosts } => {
                let frame = ServerMsg::Devices { devices, hosts };
                st.devices = Some(frame.clone());
                // The change a tier verb asked for is in this list.
                st.requests.retain(|_, r| !r.is_tier);
                let mut sent: HashSet<String> = HashSet::new();
                for (key, tx) in &st.subscribers {
                    let _ = tx.send(frame.clone());
                    sent.insert(key.clone());
                }
                let now = Instant::now();
                let pending: Vec<_> = st.lists.drain(..).collect();
                for (t, key, tx) in pending {
                    if now.duration_since(t) < LIST_TTL && !sent.contains(&key) {
                        let _ = tx.send(frame.clone());
                    }
                }
            }
            ServerMsg::DeviceAdminLevel { level, pair_from } => {
                let effective = level.min_with(self.local);
                st.level = Some((effective, pair_from.clone()));
                for tx in st.subscribers.values() {
                    let _ = tx.send(ServerMsg::DeviceAdminLevel {
                        level: effective,
                        pair_from: pair_from.clone(),
                    });
                }
            }
            // Anything else the primary wrote (Welcome, Hosts, a refusal) is
            // not for a local client.
            _ => {}
        }
    }
}

fn admin_request_id(msg: &ClientMsg) -> String {
    match msg {
        ClientMsg::DevicePairStart { request_id, .. }
        | ClientMsg::DevicePairCancel { request_id, .. }
        | ClientMsg::DeviceList { request_id }
        | ClientMsg::DeviceRevoke { request_id, .. }
        | ClientMsg::DeviceSetTier { request_id, .. }
        | ClientMsg::DeviceSetAdmin { request_id, .. } => request_id.clone(),
        _ => String::new(),
    }
}

// ── the connection ────────────────────────────────────────────────────────────

/// What the uplink task needs from the daemon.
pub(super) struct Env {
    pub(super) setup: SatelliteSetup,
    /// Where the HMAC key for pseudonymous tags lives (created at first start).
    pub(super) tag_key_path: std::path::PathBuf,
    pub(super) tx: broadcast::Sender<ServerMsg>,
    pub(super) sensitive: SensitiveTags,
    pub(super) dispatch: LocalDispatch,
    pub(super) relay: Arc<UplinkRelay>,
    pub(super) timings: UplinkTimings,
    /// `config.toml`, read when a secured token meets a `ws://` config: if the
    /// file itself still says `ws://` a restart does not help. `None` (tests):
    /// always "restart".
    pub(super) config_path: Option<std::path::PathBuf>,
    /// The picture store and flag of agent visuals (`None`: no pictures).
    pub(super) visuals: Option<UplinkVisuals>,
}

/// The deadline on every step of dialling, talking to and dropping the primary.
/// Nothing on the uplink may wait on the peer without one: a peer that went
/// away mid-sleep never answers, and an await with no deadline on such a socket
/// is a satellite that never reconnects.
#[derive(Debug, Clone, Copy)]
pub struct UplinkTimings {
    /// TCP connect plus the WebSocket upgrade.
    pub connect: Duration,
    /// The primary's `Welcome` after the `Hello`.
    pub welcome: Duration,
    /// One frame written to the socket (a peer that stopped reading blocks it).
    pub send: Duration,
    /// The close handshake, before the stream is dropped regardless.
    pub close: Duration,
    /// Nothing at all from the primary (it pings every 20 s) for this long
    /// ends the session. Measured on the monotonic and the wall clock, so a
    /// sleep counts.
    pub idle: Duration,
    /// How often a live session checks `idle`.
    pub guard_tick: Duration,
    /// How often the watchdog looks.
    pub watchdog_tick: Duration,
    /// Past the time the next dial was due by this much, the watchdog forces
    /// one (about twice the longest backoff).
    pub watchdog_slack: Duration,
    /// A personal satellite whose uplink is down this long drops its copy of
    /// the primary's manual states (rows then show with none).  A reconnect
    /// inside it keeps the copy, so a quick redial never flickers a row.
    pub mirror_grace: Duration,
}

impl Default for UplinkTimings {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(15),
            welcome: Duration::from_secs(15),
            send: Duration::from_secs(15),
            close: Duration::from_secs(2),
            idle: Duration::from_secs(75),
            guard_tick: Duration::from_secs(5),
            watchdog_tick: Duration::from_secs(15),
            watchdog_slack: BACKOFF_CAP * 2,
            mirror_grace: Duration::from_secs(30),
        }
    }
}

/// The wall clock, replaceable so a test can jump it.
#[derive(Clone)]
struct Clock(Arc<dyn Fn() -> SystemTime + Send + Sync>);

impl Clock {
    fn system() -> Self {
        Self(Arc::new(SystemTime::now))
    }

    fn now(&self) -> SystemTime {
        (self.0)()
    }

    fn since(&self, then: SystemTime) -> Duration {
        self.now().duration_since(then).unwrap_or_default()
    }
}

/// What the watchdog reads: is a session up, and by when is the next step of
/// the reconnect loop (a dial, or the end of a wait) due.
struct Liveness {
    clock: Clock,
    state: Mutex<LiveState>,
    /// The watchdog's way to abandon the loop's current attempt or wait.
    restart: tokio::sync::Notify,
}

struct LiveState {
    connected: bool,
    progress_at: SystemTime,
    /// The same moment on the monotonic clock: with `progress_at` it says
    /// whether a wall-clock jump had already happened when the loop last moved.
    progress_mono: tokio::time::Instant,
    due_by: SystemTime,
}

impl Liveness {
    fn new(clock: Clock, slack: Duration) -> Arc<Self> {
        let now = clock.now();
        Arc::new(Self {
            clock,
            state: Mutex::new(LiveState {
                connected: false,
                progress_at: now,
                progress_mono: tokio::time::Instant::now(),
                due_by: now + slack,
            }),
            restart: tokio::sync::Notify::new(),
        })
    }

    /// The loop made progress; the next step is due within `within`.
    fn expect(&self, within: Duration) {
        let now = self.clock.now();
        let mut st = self.state.lock().unwrap();
        st.progress_at = now;
        st.progress_mono = tokio::time::Instant::now();
        st.due_by = now + within;
    }

    fn set_connected(&self, connected: bool) {
        if let Ok(mut st) = self.state.lock() {
            st.connected = connected;
        }
    }
}

/// An independent task: when no session is up and the reconnect loop has made no
/// progress for longer than it said it would, say so and force a fresh dial.
///
/// A tick that finds the wall clock far ahead of the monotonic one is the
/// machine waking from sleep, not a stalled loop: it says so (at INFO) and
/// redials without calling that a stall. If the loop itself already redialled
/// after the jump (its own wait ended on the wall clock), the dial it started is
/// left alone: cancelling it would be a second dial for one wake.
async fn watchdog(live: Arc<Liveness>, tick: Duration, slack: Duration) {
    let mut last_wall = live.clock.now();
    let mut last_mono = tokio::time::Instant::now();
    loop {
        tokio::time::sleep(tick).await;
        let now = live.clock.now();
        let jumped = now
            .duration_since(last_wall)
            .unwrap_or_default()
            .saturating_sub(last_mono.elapsed());
        let (prev_wall, prev_mono) = (last_wall, last_mono);
        last_wall = now;
        last_mono = tokio::time::Instant::now();
        let stalled = {
            let mut st = live.state.lock().unwrap();
            if st.connected {
                continue;
            }
            // The wall clock got ahead of the monotonic one between the last
            // tick and the loop's last step: the jump came first, so the step
            // (a dial) is already the redial it would have asked for.
            let ahead_at_progress = st
                .progress_at
                .duration_since(prev_wall)
                .unwrap_or_default()
                .saturating_sub(st.progress_mono.saturating_duration_since(prev_mono));
            if jumped >= tick && ahead_at_progress >= tick {
                continue;
            }
            if jumped < tick && now <= st.due_by {
                continue;
            }
            let stalled = now.duration_since(st.progress_at).unwrap_or_default();
            st.progress_at = now;
            st.due_by = now + slack;
            (jumped >= tick).then_some(jumped).ok_or(stalled)
        };
        match stalled {
            Ok(jumped) => info!(
                "uplink: system clock jumped {}s (sleep?); redialling",
                jumped.as_secs()
            ),
            Err(stalled) => warn!(
                "uplink stalled for {}s; forcing a redial",
                stalled.as_secs()
            ),
        }
        live.restart.notify_one();
    }
}

/// The live connection's channels and the replay cache, under one lock so a
/// frame is either in the replay or sent live, never both and never neither.
struct Shared {
    forwarder: Forwarder,
    /// The retained frames as broadcast (unfiltered), by [`cache_key`].
    cache: BTreeMap<String, ServerMsg>,
    publish: Option<mpsc::Sender<UplinkFrame>>,
    /// The relay that holds the approvals switch and the per-focus switches,
    /// for the push facts on `approval_pending`. A dangling one (no relay)
    /// stamps nothing. Lock order: `Shared`, then the relay's own locks.
    relay: std::sync::Weak<UplinkRelay>,
    /// The push facts of each focus that has had a request held, by tag.
    approval_facts: HashMap<String, ApprovalPushFacts>,
    /// The `approval_pending` last sent for each tag, as stamped, so a change
    /// of the gate alone re-sends it ([`Shared::approval_rechecks`]).
    approval_sent: HashMap<String, ServerMsg>,
    /// A test's way to panic the filter task while it holds the lock.
    #[cfg(test)]
    panic_next_publish: bool,
}

impl Shared {
    fn new(forwarder: Forwarder, relay: std::sync::Weak<UplinkRelay>) -> Self {
        Self {
            forwarder,
            cache: BTreeMap::new(),
            publish: None,
            relay,
            approval_facts: HashMap::new(),
            approval_sent: HashMap::new(),
            #[cfg(test)]
            panic_next_publish: false,
        }
    }

    /// Record the push facts of `tag`'s focus (looked up outside the lock).
    fn set_approval_facts(&mut self, tag: &str, facts: ApprovalPushFacts) {
        self.approval_facts.insert(tag.to_string(), facts);
    }

    /// The push facts stamped on a shaped frame (see [`stamp_approval_pending`])
    /// and remembered as sent. Any other frame is returned as it is.
    fn stamp(&mut self, msg: ServerMsg, raw: Option<&RawDecision>) -> ServerMsg {
        if matches!(msg, ServerMsg::DecisionRequest { .. }) {
            return match self.relay.upgrade() {
                Some(relay) => match raw {
                    Some(r) => stamp_decision_request_for(
                        &relay,
                        &self.forwarder,
                        msg,
                        &r.tag,
                        r.stays_on_host,
                    ),
                    None => stamp_decision_request(&relay, &self.forwarder, msg, None),
                },
                None => crate::ipc::peer::without_push_facts(msg),
            };
        }
        let ServerMsg::ApprovalPending { tag, .. } = &msg else {
            return msg;
        };
        let tag = tag.clone();
        let stamped = match self.relay.upgrade() {
            Some(relay) => {
                let facts = self.approval_facts.get(&tag).cloned().unwrap_or_default();
                stamp_approval_pending(&relay, &self.forwarder, msg, &facts)
            }
            None => crate::ipc::peer::without_push_facts(msg),
        };
        self.approval_sent.insert(tag, stamped.clone());
        stamped
    }

    /// The open decision's text as a card for the primary, from a work host's
    /// `decision_request` **as the daemon broadcast it**: only while the one
    /// decision gate is open for its focus (the switch is on, not sensitive, not
    /// network-driven, shareable after exemptions) and the content does not stay
    /// on the Mac. The tag is the pseudonymous one the shell carries. A personal
    /// host sends no card (its decisions travel whole), and any other frame is
    /// none.
    fn decision_card(&self, raw: &ServerMsg) -> Option<ServerMsg> {
        if self.forwarder.is_personal() {
            return None;
        }
        let ServerMsg::DecisionRequest {
            tag,
            request_id,
            prompt,
            detail,
            choices,
            deadline,
            agent_class,
            ..
        } = raw
        else {
            return None;
        };
        let relay = self.relay.upgrade()?;
        // Nobody accepted on this Mac: there is no device to give the text to,
        // so it does not cross to the primary.
        if !relay.any_device_accepted()
            || focus_decisions_gate(&relay, &self.forwarder, tag) != DecisionsGate::Open
            || crate::ipc::act::decide::stays_on_host(prompt, detail.as_deref(), choices).is_some()
            || !tag_ok_request_id(request_id)
        {
            return None;
        }
        Some(ServerMsg::DeviceDecisionCard {
            tag: pseudonymous_tag(&self.forwarder.host_key, tag),
            request_id: request_id.clone(),
            prompt: prompt.clone(),
            detail: detail.clone(),
            choices: choices.clone(),
            host: Some(self.forwarder.host.clone()),
            deadline: *deadline,
            agent_class: *agent_class,
            stays_on_host: None,
        })
    }

    /// What `filter_task` does with one broadcast: the frame to publish, or
    /// `None` to keep it home. A state frame is retained (as broadcast, so it is
    /// judged again when replayed) while it may be published, and forgotten once
    /// it may not.
    fn on_broadcast(&mut self, msg: ServerMsg) -> Option<ServerMsg> {
        // A decision that resolved is not sent again by a reconnect.
        if let ServerMsg::DecisionResolved { request_id, .. } = &msg {
            self.cache.remove(&format!("decision_request:{request_id}"));
        }
        let key = cache_key(&msg);
        let raw = key.is_some().then(|| msg.clone());
        let raw_decision = match &msg {
            ServerMsg::DecisionRequest {
                tag, stays_on_host, ..
            } => Some(RawDecision {
                tag: tag.clone(),
                stays_on_host: *stays_on_host,
            }),
            _ => None,
        };
        let out = self.forwarder.publish(msg);
        self.evict_dead_tags();
        if let (Some(k), Some(raw)) = (key, raw) {
            if out.is_some() && (self.cache.len() < MAX_CACHED || self.cache.contains_key(&k)) {
                self.cache.insert(k, raw);
            } else if out.is_none() {
                // Kept home now: it must not linger in the replay.
                self.cache.remove(&k);
            }
        }
        out.map(|m| self.stamp(m, raw_decision.as_ref()))
    }

    /// The `approval_pending` frames whose push facts the gate now changes:
    /// every retained one with a request held is shaped and stamped again, and
    /// sent only when it differs from what was last sent for its tag.
    fn approval_rechecks(&mut self) -> Vec<ServerMsg> {
        // A work satellite stamps nothing, so there is nothing to re-check; its
        // tags are pseudonymous too, so the orphan sweep below would never know
        // them and would re-send every held count each time.
        if !self.forwarder.is_personal() {
            return Vec::new();
        }
        self.evict_dead_tags();
        let held: Vec<ServerMsg> = self
            .cache
            .values()
            .filter(|m| matches!(m, ServerMsg::ApprovalPending { count, .. } if *count > 0))
            .cloned()
            .collect();
        let mut out = Vec::new();
        for raw in held {
            let Some(shaped) = self.forwarder.republish(raw) else {
                continue;
            };
            let ServerMsg::ApprovalPending { tag, .. } = &shaped else {
                continue;
            };
            let before = self
                .approval_sent
                .get(tag)
                .and_then(|m| serde_json::to_value(m).ok());
            let stamped = self.stamp(shaped, None);
            if before != serde_json::to_value(&stamped).ok() {
                out.push(stamped);
            }
        }
        out.extend(self.clear_orphaned_approvals());
        out
    }

    /// The zero-count `approval_pending` frames that tell the primary a session
    /// holds nothing.
    ///
    /// A session whose count could not be published while it was held from
    /// devices (kept, marked) lost its retained frame; once it may be
    /// published again the primary is told it holds nothing, so no stale item
    /// outlives it there. A focus the registry forgot is forgotten here too.
    fn clear_orphaned_approvals(&mut self) -> Vec<ServerMsg> {
        let mut out = Vec::new();
        let phi = self.forwarder.phi();
        self.approval_sent.retain(|tag, _| phi.is_known(tag));
        let orphaned: Vec<String> = self
            .approval_sent
            .iter()
            .filter(|(tag, sent)| {
                matches!(sent, ServerMsg::ApprovalPending { count, .. } if *count > 0)
                    && !self.cache.contains_key(&format!("approval_pending:{tag}"))
            })
            .map(|(tag, _)| tag.clone())
            .collect();
        for tag in orphaned {
            let none_held = ServerMsg::ApprovalPending {
                tag,
                count: 0,
                host: None,
                devices_may_answer: false,
                agent_class: None,
                repo: None,
                repo_owner: None,
            };
            if let Some(shaped) = self.forwarder.republish(none_held) {
                out.push(self.stamp(shaped, None));
            }
        }
        out
    }

    /// Forget retained frames about a tag the registry no longer holds.
    fn evict_dead_tags(&mut self) {
        let phi = self.forwarder.phi();
        self.cache.retain(|_, raw| match server_msg_tag(raw) {
            MsgTag::Tag(t) => phi.is_known(t),
            MsgTag::Untagged | MsgTag::Missing => true,
        });
    }

    /// The frames to send on a fresh connection: every retained frame, judged
    /// again now. One that is no longer shareable (its focus became sensitive
    /// or PHI while the uplink was down) is dropped from the cache too.
    #[cfg(test)]
    fn replay(&mut self) -> Vec<ServerMsg> {
        self.replay_with_cards(false)
            .into_iter()
            .map(|(_, shell)| shell)
            .collect()
    }

    /// [`Self::replay`] with each open decision's card (a work host's, subject
    /// to the same gate as when it was raised), to send ahead of its shell.
    /// A decision is judged by the tag and content as the daemon broadcast it,
    /// which the cache holds, never by what shaping left on the frame.
    ///
    /// `decisions_only` judges just the open decisions again: what a work host
    /// does when its registry changes, so a session that became protected is
    /// told to the primary as closed (its shell stamped `devices_may_answer:
    /// false` takes the card back) rather than left with a card nothing else
    /// would withdraw. A session that turned sensitive publishes nothing; the
    /// primary drops its card when the registry stops listing it.
    fn replay_with_cards(&mut self, decisions_only: bool) -> Vec<(Option<ServerMsg>, ServerMsg)> {
        self.evict_dead_tags();
        let retained: Vec<(String, ServerMsg)> = self
            .cache
            .iter()
            .filter(|(_, raw)| !decisions_only || matches!(raw, ServerMsg::DecisionRequest { .. }))
            .map(|(k, raw)| (k.clone(), raw.clone()))
            .collect();
        let mut out = Vec::new();
        let now = chrono::Utc::now();
        for (key, raw) in retained {
            // A decision whose deadline passed is over, whatever its resolution
            // frame said or did not.
            if matches!(&raw, ServerMsg::DecisionRequest { deadline: Some(d), .. } if *d <= now) {
                self.cache.remove(&key);
                continue;
            }
            let Some(shaped) = self.forwarder.republish(raw.clone()) else {
                self.cache.remove(&key);
                continue;
            };
            let card = self.decision_card(&raw);
            let raw_decision = match &raw {
                ServerMsg::DecisionRequest {
                    tag, stays_on_host, ..
                } => Some(RawDecision {
                    tag: tag.clone(),
                    stays_on_host: *stays_on_host,
                }),
                _ => None,
            };
            // The push facts are judged against the gate as it is now.
            out.push((card, self.stamp(shaped, raw_decision.as_ref())));
        }
        out
    }
}

/// Lock the shared state, recovering it if a panic poisoned it. A poisoned lock
/// would otherwise panic every later user: the filter task would die silently
/// (publishing stops while the session stays "connected") and every restarted
/// loop would panic again on its first lock. The state is a cache and some
/// channels; what a panic left half-done is judged again on the next replay.
fn lock_shared(shared: &Mutex<Shared>) -> std::sync::MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|poisoned| {
        error!("uplink: a panic left the shared forwarder state poisoned; recovering it");
        shared.clear_poison();
        poisoned.into_inner()
    })
}

/// Start the uplink: a task that filters this daemon's broadcasts as they
/// happen, and one that keeps a connection to the primary.
pub(super) fn spawn(env: Env) {
    spawn_with_clock(env, Clock::system());
}

/// [`spawn`] with the wall clock a session, the loop and the watchdog read: a
/// test moves it to make the machine "sleep" while connected.
fn spawn_with_clock(env: Env, clock: Clock) {
    // A pin that is not usable, or a pin on ws://: the uplink never starts
    // (never unpinned, never plaintext).
    let transport = match env.setup.uplink.transport() {
        Ok(t) => t,
        Err(e) => {
            // Only the uplink stops: the daemon keeps serving its Mac, which
            // is told why (`config_refused`).
            error!("uplink disabled: {e:#}");
            env.relay
                .configure_link(&env.setup.host, None, UplinkSecurity::ConfigRefused);
            return;
        }
    };
    if let Some(w) = crate::config::UplinkConfig::transport_warning(&transport) {
        warn!("{w}");
    }
    let pin = match &transport {
        UplinkTransport::Pinned(pin) => Some(pin.clone()),
        _ => None,
    };
    env.relay
        .configure_link(&env.setup.host, pin, security_of(&transport));
    let key_path = env.tag_key_path.clone();
    let host_key = match load_or_create_tag_key(&key_path) {
        Ok(k) => k,
        Err(e) => {
            error!(
                "uplink disabled: the tag key at {} is unusable: {e}",
                key_path.display()
            );
            return;
        }
    };
    env.relay.set_uplink_facts(UplinkFacts::new(
        env.setup.uplink.egress,
        env.setup.uplink.share_transcripts,
        env.setup.phi_repos.clone(),
    ));
    // The uplink alone judges sessions by what the owner's devices may see,
    // except on a work host: nothing about a sensitive focus leaves it, so
    // its forwarder reads the raw registry and the sharing setting has no
    // effect there.
    let tags = Forwarder::registry_for(env.setup.uplink.egress, &env.sensitive);
    let forwarder = Forwarder::new(
        env.setup.host.clone(),
        env.setup.uplink.egress,
        host_key,
        tags,
        env.setup.phi_repos.clone(),
        env.setup.uplink.publish_topics.clone(),
    )
    .with_share_transcripts(env.setup.uplink.share_transcripts);
    let forwarder = match &env.visuals {
        Some(v) => forwarder.with_visuals(v.share_pictures, Arc::clone(&v.store)),
        None => forwarder,
    };
    let shared = Arc::new(Mutex::new(Shared::new(
        forwarder,
        Arc::downgrade(&env.relay),
    )));
    let log_path = crate::ipc::act::activity_log::path_beside(&key_path);
    let images_dir = crate::ipc::act::image_staging::dir_beside(&log_path);
    // Pictures staged for a message that is long gone are swept at start-up
    // (each time one is staged, and hourly).
    crate::ipc::act::image_staging::sweep(&images_dir, crate::ipc::act::image_staging::SWEEP_AGE);
    // And every hour after, so a delivered picture does not outlast its 24 hours.
    tokio::spawn(crate::ipc::act::image_staging::sweep_loop(
        images_dir.clone(),
        crate::ipc::act::image_staging::SWEEP_EVERY,
        SystemTime::now,
    ));
    // The decision registry judges "may a device answer this focus" with the same
    // gate the executor uses (without a device: that is the executor's step).
    // Weak, so the registry keeps neither the uplink's state nor its relay alive.
    env.dispatch.install_decision_gate({
        let shared = Arc::downgrade(&shared);
        let relay = Arc::downgrade(&env.relay);
        Arc::new(move |tag: &str| {
            let (Some(shared), Some(relay)) = (shared.upgrade(), relay.upgrade()) else {
                return false;
            };
            let sh = lock_shared(&shared);
            focus_decisions_gate(&relay, &sh.forwarder, tag) == DecisionsGate::Open
        })
    });
    let target = Arc::new(SatelliteTarget {
        relay: Arc::downgrade(&env.relay),
        shared: Arc::clone(&shared),
        dispatch: env.dispatch.clone(),
        images_dir,
        sessions: sessions_device::SessionSources::of(&env),
    });
    let log = Arc::new(ActivityLog::open(log_path));
    let (executor, outcomes) = ActExecutor::new(
        env.setup.host.clone(),
        env.setup.uplink.egress,
        Arc::new(crate::ipc::act::clock::ActClock::default()),
        Arc::clone(&log),
        target,
    );
    executor.spawn_outcomes(outcomes);
    let _ = env.relay.executor.set(Arc::clone(&executor));
    // Subscribed here, not in the task: a broadcast right after `spawn` must
    // not be missed. A restart after a panic subscribes afresh.
    let mut first_rx = Some(env.tx.subscribe());
    tokio::spawn(supervised_task("filter", {
        let tx = env.tx.clone();
        let shared = Arc::clone(&shared);
        let dispatch = env.dispatch.clone();
        move || {
            let rx = first_rx.take().unwrap_or_else(|| tx.subscribe());
            filter_task(rx, Arc::clone(&shared), dispatch.clone())
        }
    }));
    tokio::spawn(sharing_republish_task(
        Arc::clone(&shared),
        env.sensitive.subscribe_changes(),
        env.dispatch.clone(),
    ));
    // Perri's device projection: broadcast here, shaped and retained by the
    // filter above like every other state frame (a personal host's only).
    tokio::spawn(perri_device::publisher_task(
        Arc::clone(&env.relay),
        env.tx.clone(),
    ));
    // Whether this Mac takes part in new sessions from devices (from a work
    // host too, which says only that it does not).
    tokio::spawn(sessions_device::publisher_task(
        Arc::clone(&env.relay),
        env.tx.clone(),
    ));
    // This Mac's open PRs, redacted (a work host's says only that they stay).
    if let Some(changes) = env.relay.changes() {
        let phi_repos = env.setup.phi_repos.clone();
        let dispatch = env.dispatch.clone();
        tokio::spawn(
            crate::ipc::changes_device::Publisher {
                source: changes.subscribe_source(),
                live: changes.leases().subscribe(),
                tags: env.sensitive.clone(),
                phi_repos,
                share_transcripts: Some(env.setup.uplink.share_transcripts),
                narrowed: env
                    .setup
                    .uplink
                    .publish_topics
                    .as_ref()
                    .is_some_and(|topics| !topics.contains(&Topic::AuthoredPrs)),
                focuses: Box::new(move || dispatch.focus_registry()),
                work: env.setup.uplink.egress == Egress::Work,
                host: None,
                local: false,
                tx: env.tx.clone(),
                republish: None,
            }
            .run(),
        );
    }
    // The auto-mode status card, from a work host too: the filter rebuilds it as
    // the metadata a work host may publish.
    if let Some(auto) = env.relay.perri_auto() {
        auto.attach_activity(log);
        tokio::spawn(crate::ipc::perri_auto_verbs::publish_card(
            Arc::clone(auto),
            None,
            env.tx.clone(),
        ));
    }
    tokio::spawn(approval_recheck_task(
        Arc::clone(&shared),
        env.dispatch.clone(),
    ));
    let live = Liveness::new(clock, env.timings.watchdog_slack);
    tokio::spawn(watchdog(
        Arc::clone(&live),
        env.timings.watchdog_tick,
        env.timings.watchdog_slack,
    ));
    tokio::spawn(connection_loop(env, shared, live));
}

/// When what a device may see changes (the setting, a Share or Keep, a new
/// mark), the primary's view of this host is made current again: every retained
/// frame is judged against the registry as it now is and sent. The focus list
/// among them replaces the primary's, so the focus is listed once, under its
/// real tag after a Share and under an opaque id after a Keep.
async fn sharing_republish_task(
    shared: Arc<Mutex<Shared>>,
    mut changes: tokio::sync::watch::Receiver<u64>,
    dispatch: LocalDispatch,
) {
    while changes.changed().await.is_ok() {
        // Coalesce a burst of changes into one republish.
        tokio::time::sleep(Duration::from_millis(100)).await;
        changes.borrow_and_update();
        let registry = dispatch.focus_registry();
        let mut sh = lock_shared(&shared);
        sh.forwarder.refresh_registry(&registry);
        let frames = sh.replay_with_cards(false);
        if let Some(p) = &sh.publish {
            for (card, msg) in frames {
                if let Some(card) = card {
                    let _ = p.try_send(UplinkFrame::ActReply { msg: card });
                }
                if p.try_send(UplinkFrame::Publish { msg }).is_err() {
                    note_dropped("a republished frame (the uplink's queue is full)");
                    break;
                }
            }
        }
    }
}

/// How often the push facts of every held `approval_pending` are judged again,
/// so `devices_may_answer` follows the approvals switch, a per-focus switch,
/// sharing, a keep, a sensitive mark or network steering without a new request.
/// Only a frame whose facts changed is sent.
const APPROVAL_RECHECK: Duration = Duration::from_secs(3);

async fn approval_recheck_task(shared: Arc<Mutex<Shared>>, dispatch: LocalDispatch) {
    let mut tick = tokio::time::interval(APPROVAL_RECHECK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let registry = dispatch.focus_registry();
        let mut sh = lock_shared(&shared);
        sh.forwarder.refresh_registry(&registry);
        let frames = sh.approval_rechecks();
        if let Some(p) = &sh.publish {
            for msg in frames {
                if p.try_send(UplinkFrame::Publish { msg }).is_err() {
                    note_dropped("a re-stamped approval count (the uplink's queue is full)");
                    break;
                }
            }
        }
    }
}

/// The push facts of each focus, looked up when a request is held: the agent
/// from the session manager's registry (each time, it is cheap), the
/// repository from the project's `origin` remote (once per project path, in a
/// task of its own: it runs `git`, and the filter must not wait for it; the
/// recheck sends the facts once they are known).
#[derive(Default, Clone)]
struct ApprovalFactsCache {
    /// Each project path's remote and when it was looked up. A `None` (a slow or
    /// failed `git`) is looked up again after [`REMOTE_RETRY_AFTER`].
    remotes: Arc<Mutex<HashMap<String, LookedUp>>>,
}

/// A project path's remote, and when it was looked up.
type LookedUp = (Option<crate::push::owner::Remote>, Instant);

/// How long a project path with no known remote waits before `git` is asked again.
const REMOTE_RETRY_AFTER: Duration = Duration::from_secs(60);

impl ApprovalFactsCache {
    /// Record `tag`'s facts in `shared` now, with the repository if it is
    /// known already; else look it up in the background and record it then.
    fn note(&self, shared: &Arc<Mutex<Shared>>, dispatch: &LocalDispatch, tag: &str) {
        let (agent_class, project_path) = dispatch.decision_focus_facts(tag);
        let facts = move |remote: Option<crate::push::owner::Remote>| ApprovalPushFacts {
            agent_class,
            repo: remote.as_ref().map(|r| r.repo.clone()),
            repo_owner: remote.map(|r| r.owner),
        };
        let Some(path) = project_path else {
            lock_shared(shared).set_approval_facts(tag, facts(None));
            return;
        };
        let known = self
            .remotes
            .lock()
            .unwrap()
            .get(&path)
            .filter(|(remote, at)| remote.is_some() || at.elapsed() < REMOTE_RETRY_AFTER)
            .cloned();
        match known {
            Some((remote, _)) => lock_shared(shared).set_approval_facts(tag, facts(remote)),
            None => {
                lock_shared(shared).set_approval_facts(tag, facts(None));
                let (remotes, shared, tag) = (
                    Arc::clone(&self.remotes),
                    Arc::clone(shared),
                    tag.to_string(),
                );
                tokio::spawn(async move {
                    let remote = crate::push::owner::origin_remote(Path::new(&path)).await;
                    remotes
                        .lock()
                        .unwrap()
                        .insert(path, (remote.clone(), Instant::now()));
                    lock_shared(&shared).set_approval_facts(&tag, facts(remote));
                });
            }
        }
    }
}

async fn filter_task(
    mut rx: broadcast::Receiver<ServerMsg>,
    shared: Arc<Mutex<Shared>>,
    dispatch: LocalDispatch,
) {
    let facts_cache = ApprovalFactsCache::default();
    loop {
        match rx.recv().await {
            Ok(msg) => {
                // The push facts of a focus with a request held.
                if let ServerMsg::ApprovalPending { tag, count, .. } = &msg {
                    if *count > 0 {
                        facts_cache.note(&shared, &dispatch, tag);
                    }
                }
                // Which tag is which repo's: read from the registry, not guessed
                // from the frames seen so far. (Never while holding `shared`.)
                let registry = dispatch.focus_registry();
                let mut sh = lock_shared(&shared);
                #[cfg(test)]
                if std::mem::take(&mut sh.panic_next_publish) {
                    panic!("injected panic under the shared lock");
                }
                sh.forwarder.refresh_registry(&registry);
                let card = sh.decision_card(&msg);
                let registry_changed = !sh.forwarder.is_personal()
                    && matches!(msg, ServerMsg::FocusRegistryUpdated { .. });
                // The replay keeps the frame as it was broadcast, not as it was
                // filtered: it is judged again when it is replayed, against the
                // registry and the sensitive tags of that moment.
                let out = sh.on_broadcast(msg);
                if let (Some(out), Some(p)) = (out, &sh.publish) {
                    // A work host's card goes first, so the primary holds it
                    // before the shell is shown (the shell's `you_may_answer`
                    // is judged by it). Only with a shell that was published.
                    if let Some(card) = card {
                        if p.try_send(UplinkFrame::ActReply { msg: card }).is_err() {
                            note_dropped("a decision card (the uplink's queue is full)");
                        }
                    }
                    if p.try_send(UplinkFrame::Publish { msg: out }).is_err() {
                        note_dropped("a published frame (the uplink's queue is full)");
                    }
                }
                // The registry changed (a repository became protected, a focus
                // moved): the open decisions are judged again, and the primary
                // told as the gate now stands.
                if registry_changed {
                    let again = sh.replay_with_cards(true);
                    if let Some(p) = &sh.publish {
                        for (card, shell) in again {
                            if let Some(card) = card {
                                let _ = p.try_send(UplinkFrame::ActReply { msg: card });
                            }
                            if p.try_send(UplinkFrame::Publish { msg: shell }).is_err() {
                                note_dropped("a decision (the uplink's queue is full)");
                                break;
                            }
                        }
                    }
                }
            }
            Err(broadcast::error::RecvError::Lagged(n)) => {
                debug!("uplink forwarder lagged {n} broadcasts");
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}

/// The wait after a failed attempt doubles, up to a minute.
fn next_backoff(current: Duration) -> Duration {
    (current * 2).min(BACKOFF_CAP)
}

enum SessionEnd {
    /// The primary does not advertise `"uplink"`.
    NoUplink,
    /// Closed `4002 token replaced`: the token on disk is the one to use now,
    /// so dial again after [`TOKEN_REPLACED_WAIT`].
    TokenReplaced,
    /// Not dialled, and not to be until something changes on disk or the
    /// daemon restarts (a secured token on a `ws://` config). Already logged.
    Parked,
    /// The connection was admitted and then ended, after this long.
    Ended { up_for: Duration },
    /// It never got going.
    Failed(String),
}

async fn connection_loop(env: Env, shared: Arc<Mutex<Shared>>, live: Arc<Liveness>) {
    let slack = env.timings.watchdog_slack;
    supervised(
        || reconnect_loop(|| run_session(&env, &shared, &live), &live, slack),
        &live,
        slack,
    )
    .await;
}

/// Keep `make_loop`'s future running: if it panics, say so (a panic goes to
/// stderr only, and the watchdog would go on saying "forcing a redial" while
/// nothing redials), wait a backoff and start it again. Whatever the loop held
/// is released by unwinding (see [`Admitted`]).
async fn supervised<F, Fut>(mut make_loop: F, live: &Liveness, slack: Duration)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    use futures::FutureExt;
    let mut backoff = BACKOFF_START;
    loop {
        let started = tokio::time::Instant::now();
        let Err(panic) = std::panic::AssertUnwindSafe(make_loop())
            .catch_unwind()
            .await
        else {
            return;
        };
        let message = panic_message(&panic);
        live.set_connected(false);
        if started.elapsed() >= STABLE_AFTER {
            backoff = BACKOFF_START;
        }
        error!("uplink task panicked: {message}; restarting in {backoff:?}");
        live.expect(backoff + slack);
        wall_sleep(&live.clock, backoff).await;
        backoff = next_backoff(backoff);
    }
}

fn panic_message(panic: &Box<dyn std::any::Any + Send>) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(not a string)".to_string())
}

/// [`supervised`] for a task that holds nothing the watchdog watches (the
/// filter): if it panics, say so, wait a backoff and start it again. It ends
/// when the task returns.
async fn supervised_task<F, Fut>(what: &str, mut make_task: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    use futures::FutureExt;
    let mut backoff = BACKOFF_START;
    loop {
        let started = tokio::time::Instant::now();
        let Err(panic) = std::panic::AssertUnwindSafe(make_task())
            .catch_unwind()
            .await
        else {
            return;
        };
        if started.elapsed() >= STABLE_AFTER {
            backoff = BACKOFF_START;
        }
        error!(
            "uplink {what} task panicked: {}; restarting in {backoff:?}",
            panic_message(&panic)
        );
        tokio::time::sleep(backoff).await;
        backoff = next_backoff(backoff);
    }
}

/// Run sessions forever, waiting between them. The wait grows after every
/// session that did not stay up for [`STABLE_AFTER`], admitted or not: a
/// primary that welcomes this satellite and then closes it (a revoked token,
/// two satellites sharing one) would otherwise be redialled, and the replay
/// resent, every second.
///
/// An attempt and a wait are both abandoned when the watchdog says so, and the
/// loop dials again at once: no future of a dead connection can hold it.
async fn reconnect_loop<F, Fut>(mut run: F, live: &Liveness, slack: Duration)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = SessionEnd>,
{
    let mut backoff = BACKOFF_START;
    loop {
        live.expect(slack);
        let ended = tokio::select! {
            out = run() => out,
            _ = live.restart.notified() => continue,
        };
        let wait = match ended {
            SessionEnd::NoUplink => {
                warn!("the primary does not advertise uplink support; trying again in 10 minutes");
                NO_UPLINK_RETRY
            }
            SessionEnd::TokenReplaced => {
                info!("uplink: the primary replaced this satellite's token; reconnecting with the new one");
                backoff = BACKOFF_START;
                TOKEN_REPLACED_WAIT
            }
            SessionEnd::Parked => BACKOFF_CAP,
            SessionEnd::Ended { up_for } if up_for >= STABLE_AFTER => {
                info!("uplink to the primary closed; reconnecting");
                backoff = BACKOFF_START;
                backoff
            }
            SessionEnd::Ended { up_for } => {
                warn!("uplink closed after {up_for:?}; retrying in {backoff:?}");
                let w = backoff;
                backoff = next_backoff(backoff);
                w
            }
            SessionEnd::Failed(why) => {
                warn!("uplink could not connect: {why}; retrying in {backoff:?}");
                let w = backoff;
                backoff = next_backoff(backoff);
                w
            }
        };
        live.expect(wait + slack);
        tokio::select! {
            _ = wall_sleep(&live.clock, wait) => {}
            _ = live.restart.notified() => {}
        }
    }
}

/// How long the primary has been silent, by whichever clock says longer: the
/// monotonic one does not run while the machine sleeps, the wall clock does.
fn silent_for(clock: &Clock, heard_at: tokio::time::Instant, heard_wall: SystemTime) -> Duration {
    heard_at.elapsed().max(clock.since(heard_wall))
}

/// Wait `wait`, by whichever clock gets there first: the monotonic one does not
/// run while the machine sleeps, so a wait that spanned a sleep ends on the
/// wall clock the moment the machine wakes.
async fn wall_sleep(clock: &Clock, wait: Duration) {
    let wall_start = clock.now();
    let mono_start = tokio::time::Instant::now();
    loop {
        let elapsed = clock.since(wall_start).max(mono_start.elapsed());
        if elapsed >= wait {
            return;
        }
        tokio::time::sleep((wait - elapsed).min(WALL_POLL)).await;
    }
}

fn read_token(path: &Path) -> Result<String, String> {
    require_private(path, "uplink token").map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            format!("cannot read the token at {}: {e}", path.display())
        } else {
            e.to_string()
        }
    })?;
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read the token at {}: {e}", path.display()))?;
    let token = raw.trim().to_string();
    if token.is_empty() {
        return Err(format!(
            "the token file {} is empty; run `nostromo uplink pair`",
            path.display()
        ));
    }
    Ok(token)
}

/// After the fallback worked: the previous token becomes the token again, and
/// it is not secured (it was minted in the clear).
fn restore_previous(token_path: &Path, previous_path: &Path) -> std::io::Result<()> {
    std::fs::rename(previous_path, token_path)?;
    match std::fs::remove_file(crate::uplink_cli::secured_marker_path(token_path)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

type Ws = crate::ipc::tls::UplinkWs;

/// Write one frame, giving up after `limit`: a peer that stopped reading would
/// otherwise block the write (and everything after it) for ever.
async fn send_frame(ws: &mut Ws, frame: &UplinkFrame, limit: Duration) -> Result<(), String> {
    let text = serde_json::to_string(frame).map_err(|e| e.to_string())?;
    match tokio::time::timeout(limit, ws.send(Message::Text(text))).await {
        Ok(sent) => sent.map_err(|e| e.to_string()),
        Err(_) => Err(format!(
            "the primary took no data for {}s; dropping the connection",
            limit.as_secs_f32()
        )),
    }
}

/// Drop the stream without waiting for the peer: the close handshake gets
/// `limit`, then the stream goes either way.
async fn close_bounded(mut ws: Ws, limit: Duration) {
    let _ = tokio::time::timeout(limit, ws.close(None)).await;
}

/// What a live session holds on the rest of the daemon. Dropping it (however the
/// session ends, including the future being dropped by the watchdog) takes the
/// publish channel and the relay's uplink back and closes every routed read.
struct Admitted<'a> {
    env: &'a Env,
    shared: &'a Arc<Mutex<Shared>>,
    live: &'a Liveness,
    routed: RoutedReads,
    /// The queue to this connection's act worker. Dropped with the session,
    /// after the reply sink is cleared, so the worker ends with the connection.
    act_tx: Option<mpsc::Sender<ActWork>>,
}

impl Drop for Admitted<'_> {
    fn drop(&mut self) {
        lock_shared(self.shared).publish = None;
        if let Some(exec) = self.env.relay.executor() {
            exec.set_reply(None);
        }
        self.act_tx = None;
        self.env.relay.set_up(None);
        self.routed.close_all(&self.env.dispatch);
        self.live.set_connected(false);
        self.live.expect(self.env.timings.watchdog_slack);
    }
}

/// Why the primary did not welcome this satellite.
enum WelcomeFail {
    /// `Unauthorized` (or a 4001 close): the token is not one it knows.
    Unauthorized,
    /// Anything else.
    Other(String),
}

/// Hello as this satellite and read the primary's `Welcome`: its features.
async fn hello_welcome(env: &Env, ws: &mut Ws) -> Result<Vec<String>, WelcomeFail> {
    let t = env.timings;
    let hello = UplinkFrame::Client {
        msg: ClientMsg::Hello {
            client_id: format!("satellite-{}", env.setup.host),
            protocol_version: PROTOCOL_VERSION,
            client_kind: None,
            client_build: None,
            // Declares nothing: this daemon attaches to nothing on the primary.
            capabilities: vec![],
            role: Some(HelloRole::Satellite {
                host: env.setup.host.clone(),
                egress: env.setup.uplink.egress,
            }),
        },
    };
    send_frame(ws, &hello, t.send)
        .await
        .map_err(WelcomeFail::Other)?;
    // The primary's `Welcome`, which says whether it serves uplinks.
    let welcome = tokio::time::timeout(t.welcome, async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(t))) => {
                    if let Ok(UplinkFrame::Server {
                        msg: ServerMsg::Welcome { features, .. },
                    }) = serde_json::from_str::<UplinkFrame>(&t)
                    {
                        return Ok(features);
                    }
                    // A refusal (Unauthorized) or anything else before it.
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) {
                        let ty = v
                            .get("msg")
                            .unwrap_or(&v)
                            .get("type")
                            .and_then(|t| t.as_str())
                            .unwrap_or("");
                        if ty == "unauthorized" {
                            return Err(WelcomeFail::Unauthorized);
                        }
                    }
                }
                Some(Ok(Message::Close(f))) => {
                    if f.as_ref()
                        .is_some_and(|f| u16::from(f.code) == CLOSE_UNAUTHORIZED)
                    {
                        return Err(WelcomeFail::Unauthorized);
                    }
                    return Err(WelcomeFail::Other(format!(
                        "closed by the primary (code {})",
                        f.map_or(0, |f| u16::from(f.code))
                    )));
                }
                Some(Ok(_)) => {}
                Some(Err(_)) => {
                    return Err(WelcomeFail::Other(
                        "the connection failed before Welcome".into(),
                    ))
                }
                None => return Err(WelcomeFail::Other("closed before Welcome".to_string())),
            }
        }
    })
    .await;
    match welcome {
        Err(_) => Err(WelcomeFail::Other("no Welcome from the primary".into())),
        Ok(r) => r,
    }
}

/// The primary's close codes this side reads.
const CLOSE_UNAUTHORIZED: u16 = 4001;
const CLOSE_TOKEN_REPLACED: u16 = 4002;

/// The link state a transport shows while its handshakes succeed.
/// Whether `config.toml` at `path` names a `ws://` uplink url (what a restart
/// would run). `false` when there is no path or the file does not say.
fn config_on_disk_is_plaintext(path: Option<&Path>) -> bool {
    let Some(path) = path else {
        return false;
    };
    crate::config::Config::load(Some(path))
        .ok()
        .and_then(|c| c.uplink)
        .is_some_and(|u| crate::ipc::tls::scheme_of(u.url.trim()) == "ws")
}

fn security_of(transport: &UplinkTransport) -> UplinkSecurity {
    match transport {
        UplinkTransport::Pinned(_) => UplinkSecurity::Pinned,
        UplinkTransport::PublicRoots => UplinkSecurity::PublicRoots,
        UplinkTransport::Plaintext => UplinkSecurity::Plaintext,
    }
}

/// Dial the primary with `token` under `transport`'s rules, and record what a
/// failure says about the link (a changed key, a refusal of plaintext) for the
/// local Mac. An ordinary failure (no route, a silent close) changes nothing:
/// a changed key stays shown until a pinned handshake succeeds.
async fn dial(env: &Env, transport: &UplinkTransport, token: &str) -> Result<Ws, String> {
    let t = env.timings;
    let url = env.setup.uplink.url.as_str();
    match tokio::time::timeout(
        t.connect,
        crate::ipc::tls::connect_uplink(url, transport, Some(token)),
    )
    .await
    {
        Ok(Ok(ws)) => Ok(ws),
        Ok(Err(ConnectFail::KeyChanged { seen_fingerprint })) => {
            if env
                .relay
                .set_link_state(UplinkSecurity::KeyChanged, Some(seen_fingerprint.clone()))
            {
                error!(
                    "uplink: the primary's key changed (it presented {seen_fingerprint}); not connecting until it matches the pin. Check `nostromo tls show` on the primary."
                );
            }
            Err("primary key changed".into())
        }
        Ok(Err(ConnectFail::SecureLinkNeeded)) => {
            if env
                .relay
                .set_link_state(UplinkSecurity::SecureLinkNeeded, None)
            {
                warn!(
                    "uplink: the primary refuses plaintext (require_tls); secure this link with `nostromo uplink secure` (see `nostromo device pair --satellite {}` on the primary)",
                    env.setup.host
                );
            }
            Err("the primary needs a secure link (426 tls_required)".into())
        }
        Ok(Err(ConnectFail::WrongScheme)) => {
            Err("the uplink url does not fit its transport".into())
        }
        Ok(Err(ConnectFail::Unreachable(why))) => Err(why),
        Err(_) => Err(format!(
            "no connection to {} after {}s",
            env.setup.uplink.url,
            t.connect.as_secs_f32()
        )),
    }
}

async fn run_session(env: &Env, shared: &Arc<Mutex<Shared>>, live: &Liveness) -> SessionEnd {
    let t = env.timings;
    // Down on entry and on every way out; up only while this session's primary
    // lists `agent_visuals_v1` (the picture tool's `primary_not_ready`).
    let visuals_flag = VisualsFlagGuard::new(env.visuals.as_ref());
    let transport = match env.setup.uplink.transport() {
        Ok(t) => t,
        Err(e) => return SessionEnd::Failed(format!("{e:#}")),
    };
    let token_path = &env.setup.uplink.token_path;
    // Read at every dial: `uplink secure` may have replaced it.
    let token = match read_token(token_path) {
        Ok(t) => t,
        Err(e) => return SessionEnd::Failed(e),
    };
    // A secured token never goes on ws://: this daemon runs the config it
    // started with, so it waits for a restart (the new config is wss://).
    if transport == UplinkTransport::Plaintext
        && crate::uplink_cli::secured_marker_path(token_path).exists()
    {
        let state = if config_on_disk_is_plaintext(env.config_path.as_deref()) {
            UplinkSecurity::ResecureNeeded
        } else {
            UplinkSecurity::RestartNeeded
        };
        if env.relay.set_link_state(state, None) {
            if state == UplinkSecurity::ResecureNeeded {
                warn!("the uplink token was secured but config.toml still says ws://; run `nostromo uplink secure` again");
            } else {
                warn!("the uplink was secured; restart nostromd to use wss://");
            }
        }
        return SessionEnd::Parked;
    }
    let previous_path = crate::uplink_cli::previous_token_path(token_path);
    let mut ws = match dial(env, &transport, &token).await {
        Ok(ws) => ws,
        Err(why) => return SessionEnd::Failed(why),
    };
    // The handshake succeeded (pinned: the key matched): a changed key or a
    // refused plaintext link is over. An unfinished rotation stays shown.
    if env.relay.link_state() != Some(UplinkSecurity::RotationIncomplete) {
        env.relay.set_link_state(security_of(&transport), None);
    }
    let mut fell_back = false;
    let features = match hello_welcome(env, &mut ws).await {
        Ok(f) => f,
        // The new token from `uplink secure` was refused before it ever
        // worked (the primary dropped it unused after 24 h): the old one,
        // once, over wss:// only.
        Err(WelcomeFail::Unauthorized)
            if matches!(transport, UplinkTransport::Pinned(_))
                && previous_path.exists()
                && !env.relay.previous_tried.swap(true, Ordering::SeqCst) =>
        {
            close_bounded(ws, t.close).await;
            let Ok(previous) = read_token(&previous_path) else {
                return SessionEnd::Failed(
                    "the primary refused this satellite (unauthorized)".into(),
                );
            };
            ws = match dial(env, &transport, &previous).await {
                Ok(ws) => ws,
                Err(why) => return SessionEnd::Failed(why),
            };
            match hello_welcome(env, &mut ws).await {
                Ok(f) => {
                    fell_back = true;
                    f
                }
                Err(_) => {
                    close_bounded(ws, t.close).await;
                    return SessionEnd::Failed(
                        "the primary refused this satellite's new and previous tokens (unauthorized)".into(),
                    );
                }
            }
        }
        Err(WelcomeFail::Unauthorized) => {
            close_bounded(ws, t.close).await;
            return SessionEnd::Failed("the primary refused this satellite (unauthorized)".into());
        }
        Err(WelcomeFail::Other(e)) => {
            close_bounded(ws, t.close).await;
            return SessionEnd::Failed(e);
        }
    };
    if fell_back {
        // The old token is the one again: it was minted in the clear, so it is
        // not secured; the pin stays. Securing must be done again.
        match restore_previous(token_path, &previous_path) {
            Ok(()) => warn!(
                "uplink: the new token was no longer valid on the primary; using the previous one again. Run `nostromo uplink secure` again with a new code."
            ),
            Err(e) => error!("uplink: could not put the previous token back: {e}"),
        }
        env.relay
            .set_link_state(UplinkSecurity::RotationIncomplete, None);
    } else {
        // The token on disk worked: the one it replaced is never presented again.
        if let Err(e) = std::fs::remove_file(&previous_path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                warn!(
                    event = "uplink.previous_not_deleted",
                    kind = ?e.kind(),
                    "the replaced uplink token could not be deleted"
                );
            }
        }
    }
    if !features.iter().any(|f| f == FEATURE_UPLINK) {
        close_bounded(ws, t.close).await;
        return SessionEnd::NoUplink;
    }
    if features
        .iter()
        .any(|f| f == crate::ipc::protocol::FEATURE_AGENT_VISUALS)
    {
        visuals_flag.raise();
    }
    // A satellite publishes; the only thing it follows is the device list.
    let subscribe = UplinkFrame::Client {
        msg: ClientMsg::Subscribe {
            topics: vec![Topic::Devices],
            renders_decisions: false,
            renders_approvals: false,
            capabilities: vec![],
            operator_nonce: None,
            resume: Default::default(),
            seq_epoch: None,
        },
    };
    if let Err(e) = send_frame(&mut ws, &subscribe, t.send).await {
        return SessionEnd::Failed(e);
    }

    let (out_tx, mut out_rx) = mpsc::channel::<UplinkFrame>(OUT_QUEUE);
    let (pub_tx, mut pub_rx) = mpsc::channel::<UplinkFrame>(PUBLISH_QUEUE);
    {
        // Replay what is retained, then go live, atomically.
        // The registry is read before the lock, as everywhere else.
        let registry = env.dispatch.focus_registry();
        let mut sh = lock_shared(shared);
        sh.forwarder.refresh_registry(&registry);
        for (card, msg) in sh.replay_with_cards(false) {
            if let Some(card) = card {
                let _ = pub_tx.try_send(UplinkFrame::ActReply { msg: card });
            }
            let _ = pub_tx.try_send(UplinkFrame::Publish { msg });
        }
        sh.publish = Some(pub_tx.clone());
    }
    env.relay.set_up(Some(out_tx.clone()));
    attach_replica(env);
    if let Some(handle) = env.dispatch.perri_queue_handle() {
        handle.link_restored();
    }
    // Device actions run one at a time, in arrival order, off this loop (a
    // session write may block); their answers go up this connection.
    let act_tx = env.relay.executor().map(|exec| {
        exec.set_reply(Some(act_reply_sink(out_tx.clone())));
        spawn_act_worker(Arc::clone(exec))
    });
    let mut session = Admitted {
        env,
        shared,
        live,
        routed: RoutedReads::default(),
        act_tx,
    };
    live.set_connected(true);
    let admitted_at = tokio::time::Instant::now();
    info!(host = %env.setup.host, "uplink connected");

    let mut guard = tokio::time::interval(t.guard_tick);
    guard.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The last time the primary said anything at all (its pings count): on the
    // monotonic clock and the wall clock, so a sleep is silence too.
    let mut heard_at = tokio::time::Instant::now();
    let mut heard_wall = live.clock.now();
    let mut pace = tokio::time::interval(PUBLISH_SPACING);
    pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut may_publish = true;
    let mut replaced = false;
    let personal = env.setup.uplink.egress == Egress::Personal;
    let reason: Result<(), String> = loop {
        tokio::select! {
            _ = pace.tick() => may_publish = true,
            frame = pub_rx.recv(), if may_publish => {
                let Some(frame) = frame else { break Ok(()) };
                may_publish = false;
                if let Err(e) = send_frame(&mut ws, &frame, t.send).await { break Err(e); }
            }
            frame = out_rx.recv() => {
                let Some(frame) = frame else { break Ok(()) };
                if let Err(e) = send_frame(&mut ws, &frame, t.send).await { break Err(e); }
            }
            _ = guard.tick() => {
                let silent = silent_for(&live.clock, heard_at, heard_wall);
                if silent >= t.idle {
                    break Err(format!(
                        "heartbeat timeout: nothing from the primary for {}s",
                        silent.as_secs()
                    ));
                }
            }
            incoming = ws.next() => {
                if matches!(incoming, Some(Ok(_))) {
                    heard_at = tokio::time::Instant::now();
                    heard_wall = live.clock.now();
                }
                match incoming {
                    Some(Ok(Message::Text(t))) => {
                        match serde_json::from_str::<UplinkFrame>(&t) {
                            // Only here, on this satellite's own uplink, does the
                            // primary's manual-state traffic arrive.
                            Ok(UplinkFrame::Server { msg }) if is_hidden_frame(&msg) => {
                                deliver_hidden(env, personal, msg);
                            }
                            Ok(UplinkFrame::Server { msg }) => env.relay.from_primary(msg),
                            Ok(UplinkFrame::Request { id, msg, device_id, replay_end }) => {
                                handle_request_from(env, shared, &mut session.routed, &out_tx, personal, id, msg, device_id, replay_end);
                            }
                            Ok(UplinkFrame::Look { id }) => session.routed.look(&id),
                            Ok(UplinkFrame::Act { device_id, msg, client_build, .. }) => match &session.act_tx {
                                Some(tx) => {
                                    if tx.try_send((device_id, msg, client_build)).is_err() {
                                        note_dropped("a device action (the action queue is full)");
                                    }
                                }
                                None => note_dropped("a device action (no executor)"),
                            },
                            // `client`, `publish` and `reply` only ever go upward.
                            Ok(_) | Err(_) => note_dropped("a frame that is not a server or request envelope"),
                        }
                    }
                    Some(Ok(Message::Close(Some(f)))) if u16::from(f.code) == CLOSE_TOKEN_REPLACED => {
                        replaced = true;
                        break Ok(());
                    }
                    Some(Ok(Message::Close(_))) | None => break Ok(()),
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break Err("the connection to the primary failed".to_string()),
                }
            }
        }
    };

    // Whatever ended it: nothing is published, every pairing is told it is
    // lost, and every routed read's local connection is closed (the guard),
    // and only then the old stream is let go, with a deadline on the goodbye.
    drop(session);
    // Nobody can be looking from the other end of a link that is gone.
    if let Some(changes) = env.relay.changes() {
        changes.drop_holder(crate::ipc::changes_device::UPLINK_HOLDER);
    }
    // A manual-state write still waiting on the primary fails now, and the
    // copy of the primary's states is dropped if it stays down.
    if let Some(handle) = env.dispatch.perri_queue_handle() {
        handle.replica_link().link_down();
        handle.link_lost(env.timings.mirror_grace);
    }
    close_bounded(ws, t.close).await;
    if let Err(e) = reason {
        info!("uplink ended: {e}");
    }
    if replaced {
        return SessionEnd::TokenReplaced;
    }
    SessionEnd::Ended {
        up_for: admitted_at.elapsed(),
    }
}

/// Is `msg` part of the primary's manual-state traffic to a replica?
fn is_hidden_frame(msg: &ServerMsg) -> bool {
    matches!(
        msg,
        ServerMsg::PerriHiddenSync { .. }
            | ServerMsg::PerriHiddenWriteResult { .. }
            | ServerMsg::PerriHiddenHistoryResp { .. }
    )
}

/// Give a replica queue handle the way up to the primary (this uplink).
fn attach_replica(env: &Env) {
    if env.setup.uplink.egress != Egress::Personal {
        return;
    }
    let handle = env.dispatch.perri_queue_handle();
    if let Some(handle) = handle {
        if handle.mode() == crate::data::perri_curation::StoreMode::Replica {
            let link: Arc<dyn crate::data::perri_curation::handle::PrimaryLink> = env.relay.clone();
            handle.replica_link().attach(link);
        }
    }
}

/// A manual-state frame the primary wrote to this uplink: the set, or the
/// answer to a write or a read this satellite sent.  A work satellite is
/// never sent one; if one arrives it is dropped (a closed word is logged).
fn deliver_hidden(env: &Env, personal: bool, msg: ServerMsg) {
    use crate::data::perri_curation::{handle::ReplicaAnswer, StoreMode};
    if !personal {
        warn!(
            code = "not_on_this_mac",
            "a manual-state frame for a work satellite dropped"
        );
        return;
    }
    let handle = env.dispatch.perri_queue_handle();
    let Some(handle) = handle.filter(|h| h.mode() == StoreMode::Replica) else {
        return;
    };
    attach_replica(env);
    match msg {
        ServerMsg::PerriHiddenSync {
            store_revision,
            mut entries,
        } => {
            entries.truncate(crate::ipc::protocol::MAX_HIDDEN_SYNC_ENTRIES);
            debug!(entries = entries.len(), "perri hidden set received");
            handle.deliver_sync(store_revision, entries);
        }
        ServerMsg::PerriHiddenWriteResult {
            request_id,
            outcome,
            revision,
            group,
        } => handle.replica_link().answer(
            &request_id,
            ReplicaAnswer::Write {
                outcome,
                revision,
                group,
            },
        ),
        ServerMsg::PerriHiddenHistoryResp {
            request_id,
            entries,
            outcome,
        } => handle
            .replica_link()
            .answer(&request_id, ReplicaAnswer::History { outcome, entries }),
        _ => {}
    }
}

impl crate::data::perri_curation::handle::PrimaryLink for UplinkRelay {
    fn send(&self, request: crate::data::perri_curation::handle::ReplicaRequest) -> bool {
        use crate::data::perri_curation::handle::ReplicaRequest;
        let msg = match request {
            ReplicaRequest::Write {
                request_id,
                op,
                actor,
            } => {
                let w = op.to_wire();
                ClientMsg::PerriHiddenWrite {
                    request_id,
                    op: w.op,
                    repo: w.repo,
                    number: w.number,
                    reason: w.reason,
                    deferred_to: w.deferred_to,
                    until: w.until,
                    resurface_on_new_head: w.resurface_on_new_head,
                    until_head_changes: w.until_head_changes,
                    actor,
                }
            }
            ReplicaRequest::History {
                request_id,
                repo,
                number,
            } => ClientMsg::PerriHiddenHistory {
                request_id,
                repo,
                number,
            },
        };
        let st = self.state.lock().unwrap();
        st.up
            .as_ref()
            .is_some_and(|up| up.try_send(UplinkFrame::Client { msg }).is_ok())
    }
}

/// One device action for the executor: the device, its frame, and the build
/// the primary says the device reported (information only).
type ActWork = (
    String,
    ClientMsg,
    Option<crate::ipc::client_build::ClientBuild>,
);

/// How many device actions may wait for the executor.
const ACT_QUEUE: usize = 256;

/// The executor's worker for one uplink connection: actions run one at a
/// time, in the order they arrived, each on a blocking thread.
fn spawn_act_worker(exec: Arc<ActExecutor>) -> mpsc::Sender<ActWork> {
    let (tx, mut rx) = mpsc::channel::<ActWork>(ACT_QUEUE);
    tokio::spawn(async move {
        while let Some((device_id, msg, build)) = rx.recv().await {
            let exec = Arc::clone(&exec);
            let ran =
                tokio::task::spawn_blocking(move || exec.run_with_build(&device_id, &msg, build))
                    .await;
            if ran.is_err() {
                error!("a device action panicked; its received record stands (lost)");
            }
        }
    });
    tx
}

/// Where the executor's answers go: this connection's out-queue. When it is
/// full the answer is retried for up to [`ROUTED_TTL`], then dropped
/// (`ack_dropped`); the device recovers with `DeviceActStatus`.
fn act_reply_sink(out: mpsc::Sender<UplinkFrame>) -> crate::ipc::act::executor::ReplyFn {
    Arc::new(move |msg: ServerMsg| {
        let frame = UplinkFrame::ActReply { msg };
        match out.try_send(frame) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(frame)) => {
                let out = out.clone();
                let send = async move {
                    if tokio::time::timeout(ROUTED_TTL, out.send(frame))
                        .await
                        .map_or(true, |r| r.is_err())
                    {
                        warn!("ack_dropped: a device action's answer did not fit the uplink");
                    }
                };
                match tokio::runtime::Handle::try_current() {
                    Ok(h) => {
                        h.spawn(send);
                    }
                    Err(_) => warn!("ack_dropped: no runtime to retry a device action's answer"),
                }
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                warn!("ack_dropped: the uplink closed before a device action's answer");
            }
        }
    })
}

/// The executor's view of this satellite: its acceptances, the forwarder's
/// focus rules, and the session manager.
struct SatelliteTarget {
    /// Weak: the relay owns the executor that owns this target, and a strong
    /// handle would make that a cycle nothing could free.
    relay: std::sync::Weak<UplinkRelay>,
    shared: Arc<Mutex<Shared>>,
    dispatch: LocalDispatch,
    /// Where a send's pictures are staged (`act::image_staging`).
    images_dir: std::path::PathBuf,
    /// What a new session's choices are read from.
    sessions: sessions_device::SessionSources,
}

impl ActTarget for SatelliteTarget {
    fn sessions_gate(&self, device_id: &str) -> NewSessionGate {
        self.relay
            .upgrade()
            .map_or(NewSessionGate::SwitchedOff, |r| {
                sessions_device::device_sessions_gate(&r, device_id)
            })
    }

    fn plan_session(&self, choice: &SessionChoice<'_>) -> Result<SessionPlan, ActRefusal> {
        self.sessions.plan(choice)
    }

    fn start_session(&self, plan: SessionPlan, done: SessionDone) {
        self.sessions.start(plan, done);
    }

    fn standing(&self, device_id: &str) -> acceptances::Standing {
        self.relay
            .upgrade()
            .map_or(acceptances::Standing::NotAccepted, |r| {
                r.standing(device_id)
            })
    }

    fn device_name(&self, device_id: &str) -> Option<String> {
        self.relay.upgrade()?.device_name(device_id)
    }

    fn known_key(&self, device_id: &str) -> Option<crate::ipc::act::proof::PublicKey> {
        self.relay.upgrade()?.known_key(device_id)
    }

    fn focus_open(&self, tag: &str) -> bool {
        // The registry is read before the lock, as everywhere else.
        let registry = self.dispatch.focus_registry();
        let mut sh = self.shared.lock().unwrap();
        sh.forwarder.refresh_registry(&registry);
        sh.forwarder.attach_allowed(tag)
    }

    fn device_gate(&self, tag: &str) -> bool {
        self.relay.upgrade().is_some_and(|r| r.device_gate(tag))
    }

    fn approval_gate(&self, tag: &str, device_id: &str) -> ApprovalsGate {
        let Some(relay) = self.relay.upgrade() else {
            return ApprovalsGate::FocusClosed;
        };
        let registry = self.dispatch.focus_registry();
        let mut sh = self.shared.lock().unwrap();
        sh.forwarder.refresh_registry(&registry);
        let gate = device_approval_gate(&relay, &sh.forwarder, tag, device_id);
        // A closure seen here (an approve arrived while it was closed) is not
        // lost between two looks of the attach: what was offered stops counting.
        if gate != ApprovalsGate::Open {
            relay.withdraw_offers(tag, device_id);
        }
        gate
    }

    fn decision_gate(&self, tag: &str, device_id: &str) -> DecisionsGate {
        let Some(relay) = self.relay.upgrade() else {
            return DecisionsGate::FocusClosed;
        };
        // The registry is read before the lock, as everywhere else.
        let registry = self.dispatch.focus_registry();
        let mut sh = self.shared.lock().unwrap();
        sh.forwarder.refresh_registry(&registry);
        // A work host's device signed the pseudonymous tag; the gate is asked
        // of the live tag it stands for (none: the focus is closed).
        let Some(real) = sh
            .forwarder
            .real_tag_of(tag, registry.iter().map(|f| f.tag.as_str()))
        else {
            return DecisionsGate::FocusClosed;
        };
        decision_gate(&relay, &sh.forwarder, &real, device_id)
    }

    fn decide(&self, req: &DeviceDecide<'_>, device_id: &str) -> DeviceDecideResult {
        // The registry holds the real tag.
        let registry = self.dispatch.focus_registry();
        let real = self
            .shared
            .lock()
            .unwrap()
            .forwarder
            .real_tag_of(req.tag, registry.iter().map(|f| f.tag.as_str()));
        let Some(real) = real else {
            return DeviceDecideResult::FocusClosed;
        };
        // The device must still be accepted when the answer applies, not only
        // when the executor looked: judged under the registry's lock.
        let relay = self.relay.clone();
        self.dispatch
            .decide_from_device(&DeviceDecide { tag: &real, ..*req }, &|| {
                relay.upgrade().is_some_and(|r| {
                    matches!(
                        r.standing(device_id),
                        acceptances::Standing::Accepted { .. }
                    )
                })
            })
    }

    fn offered_since(&self, tag: &str, device_id: &str, card_id: &str) -> Option<u64> {
        self.relay
            .upgrade()?
            .card_offered_since(tag, device_id, card_id)
    }

    fn approve(
        &self,
        req: &crate::approvals::broker::DeviceApprove<'_>,
    ) -> crate::approvals::broker::DeviceApproveResult {
        self.dispatch.approve_from_device(req)
    }

    fn audit_refusal(
        &self,
        tag: &str,
        card_id: &str,
        device_id: &str,
        reason: crate::ipc::act::ActRefusal,
    ) {
        self.dispatch
            .record_device_refusal(tag, card_id, device_id, reason.as_str());
    }

    fn held_question(&self, tag: &str, tool_use_id: &str) -> Option<HeldQuestion> {
        let held = self
            .dispatch
            .held_approvals(tag)
            .into_iter()
            .find(|w| w.tool_use_id == tool_use_id)?;
        let question = crate::approvals::broker::is_answerable_question(&held)
            .then(|| crate::approvals::questions::parse_questions(&held.input))
            .flatten()
            .and_then(|mut q| {
                (q.len() == 1 && !q[0].multi_select).then(|| {
                    let q = q.remove(0);
                    (q.question, q.options.into_iter().map(|o| o.label).collect())
                })
            });
        Some(HeldQuestion { question })
    }

    fn answer_held(
        &self,
        tag: &str,
        tool_use_id: &str,
        answers: Vec<crate::approvals::wire::QuestionAnswer>,
        device_name: &str,
    ) -> crate::approvals::broker::DeviceAnswerResult {
        self.dispatch
            .answer_from_device(tag, tool_use_id, answers, device_name)
    }

    fn card(&self, tag: &str, turn_id: &str, block_index: u32) -> Option<CardView> {
        let turns = self
            .dispatch
            .recent_turns(tag, crate::ipc::stream_json::SCROLLBACK_TURNS);
        let at = turns.iter().position(|t| t.id == turn_id)?;
        let TurnBlock::AskQuestion {
            options,
            multi_select,
            tool_use_id,
            ..
        } = turns[at].blocks.get(block_index as usize)?
        else {
            return None;
        };
        let later = attach_view::later_user_turn(&turns, at)
            .map(|t| LaterTurn {
                device: t.sent_from.as_ref().map(|s| s.device_name.clone()),
                text: t.user_input.clone(),
            })
            // A reply typed on the Mac that still waits in the queue is an
            // answer too (it will be the next turn).
            .or_else(|| {
                self.dispatch
                    .queued_typed_texts(tag)
                    .into_iter()
                    .find(|text| options.iter().any(|o| &o.label == text))
                    .map(|text| LaterTurn { device: None, text })
            })
            // A card that is a tool call whose result is already in was answered
            // (on the Mac, in the approval form): nothing is left to answer.
            .or_else(|| {
                tool_use_id
                    .as_deref()
                    .filter(|id| attach_view::has_result(&turns, id))
                    .map(|_| LaterTurn {
                        device: None,
                        text: String::new(),
                    })
            });
        Some(CardView {
            options: options.iter().map(|o| o.label.clone()).collect(),
            multi_select: *multi_select,
            tool_use_id: tool_use_id.clone(),
            later,
        })
    }

    fn focus_label(&self, tag: &str) -> Option<String> {
        self.dispatch
            .focus_registry()
            .into_iter()
            .find(|f| f.tag == tag)
            .and_then(|f| f.label)
            .and_then(|l| {
                crate::ipc::peer::disclosable_text(&l, crate::ipc::peer::FOCUS_LABEL_MAX_CHARS)
            })
    }

    fn send(
        &self,
        tag: &str,
        text: &str,
        images: &[crate::ipc::act::images::CheckedImage],
        sender: crate::ipc::session_manager::DeviceSender,
        on_outcome: crate::ipc::session_manager::OutcomeHook,
    ) -> anyhow::Result<()> {
        // Each checked picture becomes a file the session reads, exactly as a
        // picture pasted on the Mac does; a send that fails leaves none behind.
        let paths =
            crate::ipc::act::image_staging::stage(&self.images_dir, &sender.action_id, images)?;
        let sources = images.iter().map(|i| i.source).collect();
        let sent = self
            .dispatch
            .act_send(tag, text, &paths, sources, sender, on_outcome);
        if sent.is_err() {
            crate::ipc::act::image_staging::remove(&paths);
        }
        sent
    }

    fn stop(
        &self,
        tag: &str,
        device_name: &str,
        turn_id: Option<&str>,
    ) -> anyhow::Result<StopResult> {
        self.dispatch.act_stop(tag, device_name, turn_id)
    }

    fn perri_gate(&self, device_id: &str) -> crate::ipc::act::perri::PerriGate {
        self.relay
            .upgrade()
            .map_or(crate::ipc::act::perri::PerriGate::NotPersonal, |r| {
                device_perri_gate(&r, device_id)
            })
    }

    fn perri_start(&self, device_name: &str) -> crate::ipc::act::perri::PerriStartResult {
        self.relay
            .upgrade()
            .map_or(crate::ipc::act::perri::PerriStartResult::Unavailable, |r| {
                perri_device::start(&r, device_name)
            })
    }

    fn perri_decide(
        &self,
        req: &crate::data::perri_decisions::DeviceAnswer<'_>,
    ) -> crate::data::perri_decisions::DeviceAnswerResult {
        self.relay.upgrade().map_or(
            crate::data::perri_decisions::DeviceAnswerResult::SaveFailed,
            |r| perri_device::decide(&r, req),
        )
    }

    fn perri_auto_arm(
        &self,
        op: crate::perri_auto::AutoOp,
        scope_digest: &str,
        device_name: &str,
    ) -> Result<(), crate::ipc::act::ActRefusal> {
        let relay = self
            .relay
            .upgrade()
            .ok_or(crate::ipc::act::ActRefusal::AutoUnavailable)?;
        crate::ipc::perri_auto_verbs::arm_from_device(
            relay.perri_auto(),
            op,
            scope_digest,
            device_name,
        )
    }

    fn perri_auto_off(&self, device_name: &str) -> Result<bool, crate::ipc::act::ActRefusal> {
        let relay = self
            .relay
            .upgrade()
            .ok_or(crate::ipc::act::ActRefusal::AutoUnavailable)?;
        crate::ipc::perri_auto_verbs::off_from_device(relay.perri_auto(), device_name)
    }

    fn perri_focus_label(&self, decision_id: &str) -> Option<String> {
        let relay = self.relay.upgrade()?;
        perri_device::focus_label(&relay, decision_id)
    }
}

/// One warning per kind of unexpected frame per hour.
fn note_dropped(what: &'static str) {
    static SEEN: Mutex<Option<HashMap<&'static str, Instant>>> = Mutex::new(None);
    let mut seen = SEEN.lock().unwrap();
    let map = seen.get_or_insert_with(HashMap::new);
    let now = Instant::now();
    let due = map
        .get(what)
        .is_none_or(|t| now.duration_since(*t) >= Duration::from_secs(3600));
    if due {
        map.insert(what, now);
        warn!("uplink dropped {what} from the primary");
    }
}

// ── routed reads ──────────────────────────────────────────────────────────────

/// The local connections standing in for requesters on the primary, by the
/// opaque request id: `uplink:<id>`.
#[derive(Default)]
struct RoutedReads {
    live: HashMap<String, tokio::task::JoinHandle<()>>,
    /// The attaches that asked for `replay_end`: how to ask one to look again.
    looks: HashMap<String, mpsc::UnboundedSender<()>>,
}

impl RoutedReads {
    fn close(&mut self, dispatch: &LocalDispatch, id: &str) {
        if let Some(task) = self.live.remove(id) {
            task.abort();
        }
        self.looks.remove(id);
        dispatch.close_routed(&format!("uplink:{id}"));
    }

    /// The primary asks attach `id` to look again (`UplinkFrame::Look`).
    fn look(&self, id: &str) {
        match self.looks.get(id) {
            Some(tx) => {
                let _ = tx.send(());
            }
            None => note_dropped("a look for no attach that asked for one"),
        }
    }

    fn close_all(&mut self, dispatch: &LocalDispatch) {
        let ids: Vec<String> = self.live.keys().cloned().collect();
        for id in ids {
            self.close(dispatch, &id);
        }
    }
}

/// [`handle_request_from`] for a request that names no device.
#[cfg(test)]
fn handle_request(
    env: &Env,
    shared: &Arc<Mutex<Shared>>,
    routed: &mut RoutedReads,
    out: &mpsc::Sender<UplinkFrame>,
    personal: bool,
    id: String,
    msg: ClientMsg,
) {
    handle_request_from(env, shared, routed, out, personal, id, msg, None, false);
}

/// Answer a routed Show with exactly one `visual_data` or `visual_unavailable`
/// under the request's `id` (or nothing, from a host that answers nothing).
/// The log line carries the focus tag, the picture's id and a size or a reason:
/// never the bytes, a file name or a path.
fn answer_show(
    env: &Env,
    shared: &Arc<Mutex<Shared>>,
    out: &mpsc::Sender<UplinkFrame>,
    id: String,
    tag: &str,
    visual_id: &str,
    show_id: &str,
) {
    let registry = env.dispatch.focus_registry();
    let (plan, host) = {
        let mut sh = lock_shared(shared);
        sh.forwarder.refresh_registry(&registry);
        (
            sh.forwarder.visual_plan(tag, visual_id, show_id),
            sh.forwarder.host().to_string(),
        )
    };
    let out = out.clone();
    let shared = Arc::clone(shared);
    let deliver = move |msg: ServerMsg| {
        let Some(msg) = lock_shared(&shared).forwarder.visual_reply(msg) else {
            return;
        };
        match &msg {
            ServerMsg::VisualData {
                tag,
                visual_id,
                data,
                ..
            } => info!(
                tag = %tag,
                visual_id = %visual_id,
                bytes = data.len() / 4 * 3,
                "visual_show answered"
            ),
            ServerMsg::VisualUnavailable {
                tag,
                visual_id,
                reason,
                ..
            } => info!(
                tag = %tag,
                visual_id = %visual_id,
                reason = ?reason,
                "visual_show answered"
            ),
            _ => {}
        }
        let _ = out.try_send(UplinkFrame::Reply { id, msg });
    };
    match plan {
        VisualPlan::Silent => {}
        VisualPlan::Answer(msg) => deliver(*msg),
        VisualPlan::Lookup { store, real_tag } => {
            let (tag, visual_id, show_id) =
                (tag.to_string(), visual_id.to_string(), show_id.to_string());
            tokio::task::spawn_blocking(move || {
                deliver(visual_from_store(
                    &host, &store, &real_tag, &tag, &visual_id, &show_id,
                ));
            });
        }
    }
}

/// Run one routed read, from paired device `device_id` when the primary names one.
#[allow(clippy::too_many_arguments)]
fn handle_request_from(
    env: &Env,
    shared: &Arc<Mutex<Shared>>,
    routed: &mut RoutedReads,
    out: &mpsc::Sender<UplinkFrame>,
    personal: bool,
    id: String,
    msg: ClientMsg,
    device_id: Option<String>,
    replay_end: bool,
) {
    // A paired device is (or is no longer) looking at open PRs: this Mac keeps
    // its own lease, so a lost "stopped" cannot keep it polling. No reply.
    if let ClientMsg::ChangesWatch { visible, refresh } = &msg {
        match env.relay.changes() {
            Some(changes) if personal => {
                changes.leases().watch(
                    crate::ipc::changes_device::UPLINK_HOLDER,
                    None,
                    *visible,
                    *refresh,
                );
            }
            _ => note_dropped("a changes watch this satellite does not honour"),
        }
        return;
    }
    // A drafted review's text, for the one Act device the primary named: its
    // own gate and its own targeted reply (never a routed peer).
    if let ClientMsg::PerriReviewRead { decision_id, .. } = &msg {
        if !personal || id.is_empty() || id.len() > MAX_ROUTED_ID {
            note_dropped("a review read this satellite does not answer");
            return;
        }
        perri_device::answer_review_read(env, out, id, decision_id, device_id.as_deref());
        return;
    }
    // The choices a new session may be started with, for the one device the
    // primary named: its own gate, answered to it alone.
    if let ClientMsg::NewSessionOptionsGet { request_id, .. } = &msg {
        if !personal || id.is_empty() || id.len() > MAX_ROUTED_ID {
            note_dropped("a new-session read this satellite does not answer");
            return;
        }
        sessions_device::answer_options(env, out, id, request_id, device_id.as_deref());
        return;
    }
    // Only a `personal` satellite answers, and only the six read verbs. A
    // `DecisionAnswer`, `ApprovalAnswer`, `MotherResume`, ... is never run.
    if !personal || !is_routable_read(&msg) {
        note_dropped("a request that is not a routed read for a personal satellite");
        return;
    }
    // A closed id's finished tasks are forgotten.
    routed.live.retain(|_, t| !t.is_finished());
    let RoutedReads { live, looks } = &mut *routed;
    looks.retain(|id, _| live.contains_key(id));
    // A bounded id, and a bounded number of open reads. A refusal is answered
    // under the id (a primary that sent a hostile id is not told it back if it
    // is too long to be an id of ours).
    if id.is_empty() || id.len() > MAX_ROUTED_ID {
        note_dropped("a routed request with an unusable id");
        return;
    }
    // A Show opens no routed peer and holds no `live` slot: one answer, built
    // here (the store is read off the runtime's threads).
    if let ClientMsg::VisualShow {
        tag,
        visual_id,
        show_id,
        ..
    } = &msg
    {
        answer_show(env, shared, out, id, tag, visual_id, show_id);
        return;
    }
    let msg_for_flags = msg.clone();
    // The tag of an attach: its refusals are typed and name the tag.
    let attach_tag = match &msg {
        ClientMsg::SessionAttach { tag, .. } => Some(tag.clone()),
        _ => None,
    };
    let refuse_attach = |shared: &Arc<Mutex<Shared>>, tag: &str, reason: AttachRefusal| {
        lock_shared(shared).forwarder.attach_refusal(tag, reason)
    };
    if routed.live.len() >= MAX_ROUTED && !routed.live.contains_key(&id) {
        let frame = match &attach_tag {
            Some(tag) => refuse_attach(shared, tag, AttachRefusal::Busy),
            None => Some(withheld_msg()),
        };
        if let Some(msg) = frame {
            let _ = out.try_send(UplinkFrame::Reply { id, msg });
        }
        return;
    }
    let key = format!("uplink:{id}");
    if matches!(msg, ClientMsg::SessionDetach { .. }) {
        env.dispatch
            .run_routed(msg, &key, &mpsc::unbounded_channel().0);
        routed.close(&env.dispatch, &id);
        return;
    }
    let refused = {
        let registry = env.dispatch.focus_registry();
        let mut sh = lock_shared(shared);
        sh.forwarder.refresh_registry(&registry);
        match &attach_tag {
            // An attach is refused up front for an unknown, PHI-scoped or
            // sensitive focus, and on a host that shares no transcripts.
            Some(tag) => !sh.forwarder.attach_allowed(tag),
            None => !sh.forwarder.request_allowed(&msg),
        }
    };
    if refused {
        if let Some(tag) = &attach_tag {
            // Typed, and no peer is opened: nothing of the focus is read.
            if routed.live.contains_key(&id) {
                routed.close(&env.dispatch, &id);
            }
            if let Some(msg) = lock_shared(shared).forwarder.stays_on_host_refusal(tag) {
                let _ = out.try_send(UplinkFrame::Reply { id, msg });
            }
            return;
        }
    }
    let (tx, rx) = mpsc::unbounded_channel::<ServerMsg>();
    if refused {
        let _ = tx.send(withheld_msg());
    } else if !routed.live.contains_key(&id) {
        env.dispatch.open_routed(&key, &tx);
    }
    let dispatch = env.dispatch.clone();
    let shared = Arc::clone(shared);
    let out = out.clone();
    let key_for_task = key.clone();
    if !refused {
        env.dispatch.run_routed(msg, &key, &tx);
    }
    // A paired device's attach also gets the Act tier's read-only frames; an
    // accepted Act device is shown as present on the focus while it is attached.
    let cards = matches!(
        &msg_for_flags,
        ClientMsg::SessionAttach {
            approval_cards: true,
            ..
        }
    );
    let view = (!refused && attach_tag.is_some())
        .then(|| {
            device_id.map(|device_id| ActAttach {
                relay: Arc::clone(&env.relay),
                device_id,
                cards,
                seq: env.relay.next_attach(),
            })
        })
        .flatten();
    // Only an attach that was served says its replay is queued, and may be
    // asked to look again.
    let replay_end = replay_end && attach_tag.is_some() && !refused;
    let looks = if replay_end {
        let (tx, rx) = mpsc::unbounded_channel::<()>();
        routed.looks.insert(id.clone(), tx);
        Some(rx)
    } else {
        routed.looks.remove(&id);
        None
    };
    let task = tokio::spawn(serve_routed(RoutedRead {
        rx,
        replay_end,
        looks,
        attach_tag,
        is_refused: refused,
        reply_id: id.clone(),
        out,
        shared,
        dispatch,
        key: key_for_task,
        view,
    }));
    if let Some(old) = routed.live.insert(id, task) {
        old.abort();
    }
    drop(tx);
}

/// What one routed read's task needs.
struct RoutedRead {
    /// The local connection's frames: what the read produced.
    rx: mpsc::UnboundedReceiver<ServerMsg>,
    /// Send [`UplinkFrame::ReplayEnd`] once the opening replay is queued (the
    /// primary asked: a watch's attach).
    replay_end: bool,
    /// The primary's asks to look again ([`UplinkFrame::Look`]), each answered
    /// with fresh Act frames and another `ReplayEnd`; only with `replay_end`.
    looks: Option<mpsc::UnboundedReceiver<()>>,
    /// The tag of an attach (a live subscription); `None` for a single answer.
    attach_tag: Option<String>,
    /// The request was refused up front: the one frame in `rx` is the refusal.
    is_refused: bool,
    reply_id: String,
    out: mpsc::Sender<UplinkFrame>,
    shared: Arc<Mutex<Shared>>,
    dispatch: LocalDispatch,
    key: String,
    /// Set for an attach from a paired device: what the Act tier's frames need.
    view: Option<ActAttach>,
}

/// The paired device behind a routed attach.
struct ActAttach {
    relay: Arc<UplinkRelay>,
    device_id: String,
    /// The attach asked for approval cards (`approval_cards: true`).
    cards: bool,
    /// This attach's number, for the record of what it was offered.
    seq: u64,
}

impl CardOffers {
    fn new(open_since: u64) -> Self {
        Self {
            open_since,
            cards: std::collections::HashSet::new(),
        }
    }
}

/// What an attach was offered stops counting when the attach ends.
struct OffersGuard {
    relay: Arc<UplinkRelay>,
    tag: String,
    device_id: String,
    attach: u64,
}

impl Drop for OffersGuard {
    fn drop(&mut self) {
        self.relay
            .attach_ended(&self.tag, &self.device_id, self.attach);
    }
}

/// An accepted Act device is present on a focus for as long as this lives.
struct PresenceGuard {
    relay: Arc<UplinkRelay>,
    id: String,
}

impl Drop for PresenceGuard {
    fn drop(&mut self) {
        self.relay.device_gone(&self.id);
    }
}

/// Where `tag`'s tool-permission prompts stand for device `device_id` on this
/// Mac, in order. The **one** function both card emission and the executor's
/// approve use, so a card is shown exactly when an answer would be taken:
/// 1. this satellite is personal;
/// 2. the "Approvals from devices" switch is on (else `switched_off`);
/// 3. the device is accepted here now under its current key (else `not_accepted`);
/// 4. [`Forwarder::attach_allowed`], the attach path's rule: shares transcripts,
///    not protected after `phi_repos_exempt`, not a built-in, and not held from
///    devices by session sharing;
/// 5. the per-focus device switch is open;
/// 6. the focus is not steered over the network.
///
/// Steps 4 to 6 failing is `focus_closed`. Steps 1, 2 and 4 to 6 are
/// [`focus_approvals_open`]; this function is that one with step 3 in its place.
pub(crate) fn device_approval_gate(
    relay: &UplinkRelay,
    forwarder: &Forwarder,
    tag: &str,
    device_id: &str,
) -> ApprovalsGate {
    let focus = focus_approvals_open(relay, forwarder, tag);
    // Steps 1 and 2 come before the device.
    if !forwarder.is_personal() || focus == ApprovalsGate::SwitchedOff {
        return focus;
    }
    if !matches!(
        relay.standing(device_id),
        acceptances::Standing::Accepted { .. }
    ) {
        return ApprovalsGate::NotAccepted;
    }
    focus
}

/// The part of [`device_approval_gate`] that does not depend on the device
/// (steps 1, 2 and 4 to 6, in that order): `open` when a device this Mac
/// accepts could answer `tag`'s prompts. What the uplink stamps on
/// `approval_pending` for the primary's push engine.
pub(crate) fn focus_approvals_open(
    relay: &UplinkRelay,
    forwarder: &Forwarder,
    tag: &str,
) -> ApprovalsGate {
    if !forwarder.is_personal() {
        return ApprovalsGate::FocusClosed;
    }
    if !relay.approvals_enabled() {
        return ApprovalsGate::SwitchedOff;
    }
    // The attach path's own rule, so a card is shown exactly where an attach is
    // served. On a personal host the forwarder judges by the devices view of the
    // sensitive-tag registry (`Forwarder::registry_for`), which is the session
    // sharing rule: a held session (kept, remote-shell evidence, an unexplained
    // mark, a built-in, an unreadable list) is closed, and one sharing has
    // opened to devices is not.
    if !forwarder.attach_allowed(tag) {
        return ApprovalsGate::FocusClosed;
    }
    if !relay.device_gate(tag) {
        return ApprovalsGate::FocusClosed;
    }
    if forwarder.is_network_driven(tag) {
        return ApprovalsGate::FocusClosed;
    }
    ApprovalsGate::Open
}

/// Where `tag`'s open decisions stand for device `device_id` on this Mac, in
/// order. The **one** function both the facts stamped on a decision and the
/// executor's decide use, so a decision is called answerable exactly when an
/// answer would be taken:
/// 1. the "Decisions from devices" switch is on (else `switched_off`); a work
///    satellite is held to the same gate as a personal one (`docs/device-decisions.md`,
///    "Work hosts");
/// 2. the device is accepted here now under its current key (else `not_accepted`);
/// 3. the focus is not sensitive (`SensitiveTags::tag_is_sensitive`);
/// 4. the focus is shareable after `phi_repos_exempt`
///    (`PhiScope::tag_is_shareable`).
///
/// Steps 3 and 4 failing is `focus_closed`. Steps 1, 3 and 4 are
/// [`focus_decisions_gate`]; this function is that one with step 2 in its place.
pub(crate) fn decision_gate(
    relay: &UplinkRelay,
    forwarder: &Forwarder,
    tag: &str,
    device_id: &str,
) -> DecisionsGate {
    let focus = focus_decisions_gate(relay, forwarder, tag);
    if focus == DecisionsGate::SwitchedOff {
        return focus;
    }
    if !matches!(
        relay.standing(device_id),
        acceptances::Standing::Accepted { .. }
    ) {
        return DecisionsGate::NotAccepted;
    }
    focus
}

/// The part of [`decision_gate`] that does not depend on the device (steps 1, 3
/// and 4): `open` when a device this Mac accepts could answer `tag`'s decisions.
pub(crate) fn focus_decisions_gate(
    relay: &UplinkRelay,
    forwarder: &Forwarder,
    tag: &str,
) -> DecisionsGate {
    if !relay.decisions_enabled() {
        return DecisionsGate::SwitchedOff;
    }
    // A session a network peer drove is closed too, as it is to approval cards.
    if forwarder.tags().tag_is_sensitive(tag)
        || forwarder.is_network_driven(tag)
        || !forwarder.phi().tag_is_shareable(tag)
    {
        return DecisionsGate::FocusClosed;
    }
    DecisionsGate::Open
}

/// A `decision_request` as the daemon broadcast it: the facts a work host's
/// shaping blanks, kept for the stamp.
struct RawDecision {
    tag: String,
    stays_on_host: Option<DecisionStay>,
}

/// Stamp `devices_may_answer` and `stays_on_host` on the uplink copy of a
/// `decision_request`, after the forwarder shaped it (which clears them for
/// every trust, and blanks a work host's): `devices_may_answer` is true only
/// for a satellite whose gate is open and whose content does not keep the
/// decision on the Mac. `stays_on_host` is the content's (`raw_stays_on_host`
/// is the daemon's own stamp, which a work host's shaping dropped).
/// Any other frame is returned unchanged.
pub(crate) fn stamp_decision_request(
    relay: &UplinkRelay,
    forwarder: &Forwarder,
    msg: ServerMsg,
    raw_stays_on_host: Option<DecisionStay>,
) -> ServerMsg {
    let own_tag = match &msg {
        ServerMsg::DecisionRequest { tag, .. } => tag.clone(),
        _ => return msg,
    };
    stamp_decision_request_for(relay, forwarder, msg, &own_tag, raw_stays_on_host)
}

/// [`stamp_decision_request`] judging the gate on `gate_tag`: the focus's real
/// tag. A work host's shaped frame carries the pseudonymous tag, which no focus
/// registry knows, so the gate must be asked of the tag as the daemon broadcast it.
pub(crate) fn stamp_decision_request_for(
    relay: &UplinkRelay,
    forwarder: &Forwarder,
    msg: ServerMsg,
    gate_tag: &str,
    raw_stays_on_host: Option<DecisionStay>,
) -> ServerMsg {
    let ServerMsg::DecisionRequest {
        tag,
        request_id,
        prompt,
        detail,
        choices,
        context_pane_id,
        host,
        deadline,
        agent_class,
        operator_presence,
        repo,
        repo_owner,
        stays_on_host,
        ..
    } = msg
    else {
        return msg;
    };
    // A work host's shell was blanked by the metadata shaping, `stays_on_host`
    // included: it is read from the frame as the daemon broadcast it.
    let stays_on_host = stays_on_host.or(raw_stays_on_host);
    let open = stays_on_host.is_none()
        && focus_decisions_gate(relay, forwarder, gate_tag) == DecisionsGate::Open;
    ServerMsg::DecisionRequest {
        tag,
        request_id,
        prompt,
        detail,
        choices,
        context_pane_id,
        host,
        deadline,
        agent_class,
        operator_presence,
        repo,
        repo_owner,
        devices_may_answer: open,
        stays_on_host,
        you_may_answer: false,
    }
}

/// The closed facts a personal satellite stamps on the uplink copy of
/// `approval_pending` besides `devices_may_answer`: the asking agent from the
/// fixed set and the focus's GitHub repository, read locally (never the
/// session's own name or its path).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ApprovalPushFacts {
    pub agent_class: AgentClass,
    pub repo: Option<String>,
    pub repo_owner: Option<String>,
}

/// Stamp the push facts on the uplink copy of an `approval_pending`, after the
/// forwarder shaped it. `devices_may_answer` is [`focus_approvals_open`] being
/// open with a request held; the other facts are set only with it, so a closed
/// focus contributes nothing. Whatever the frame carried is cleared first. Any
/// other frame is returned unchanged.
pub(crate) fn stamp_approval_pending(
    relay: &UplinkRelay,
    forwarder: &Forwarder,
    msg: ServerMsg,
    facts: &ApprovalPushFacts,
) -> ServerMsg {
    let ServerMsg::ApprovalPending {
        tag, count, host, ..
    } = msg
    else {
        return msg;
    };
    let open = forwarder.is_personal()
        && count > 0
        && focus_approvals_open(relay, forwarder, &tag) == ApprovalsGate::Open;
    ServerMsg::ApprovalPending {
        tag,
        count,
        host,
        devices_may_answer: open,
        agent_class: open.then_some(facts.agent_class),
        repo: facts.repo.clone().filter(|_| open),
        repo_owner: facts.repo_owner.clone().filter(|_| open),
    }
}

/// Carry one routed read's frames up the uplink, each through the forwarder,
/// until it ends. A single answer ends at its first refusal or after
/// [`ROUTED_TTL`]; an attach lives until the primary detaches it, and ends
/// itself when its focus stops being shareable (checked on every frame and
/// every [`ATTACH_RECHECK`], so an idle session is covered) or when a frame
/// of it could not be queued (`resync`).
async fn serve_routed(read: RoutedRead) {
    let RoutedRead {
        mut rx,
        mut replay_end,
        mut looks,
        attach_tag,
        is_refused,
        reply_id,
        out,
        shared,
        dispatch,
        key,
        view,
    } = read;
    let attach = attach_tag.is_some();
    // The frames of the Act tier follow the attach: which of them were sent.
    let mut act_view = AttachView::default();
    // Present on the focus while attached, when the device is accepted here.
    let _present = view
        .as_ref()
        .zip(attach_tag.as_deref())
        .and_then(|(v, tag)| {
            v.relay.is_accepted(&v.device_id)?;
            let name = v.relay.device_name(&v.device_id)?;
            v.relay.device_present(&reply_id, tag, &name);
            Some(PresenceGuard {
                relay: Arc::clone(&v.relay),
                id: reply_id.clone(),
            })
        });
    let _offers = view
        .as_ref()
        .zip(attach_tag.as_deref())
        .filter(|(v, _)| v.cards)
        .map(|(v, tag)| OffersGuard {
            relay: Arc::clone(&v.relay),
            tag: tag.to_string(),
            device_id: v.device_id.clone(),
            attach: v.seq,
        });
    let started = tokio::time::Instant::now();
    let mut changes = lock_shared(&shared).forwarder.tags().subscribe_changes();
    // An attach is checked on a timer too, so a focus that turns sensitive
    // while its session is idle stops being served within a tick.
    let mut recheck =
        tokio::time::interval_at(tokio::time::Instant::now() + ATTACH_RECHECK, ATTACH_RECHECK);
    recheck.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Set when a reply of this attach could not be queued: the phone's copy has
    // a gap, so the attach ends with `resync` instead.
    let mut gap_since: Option<tokio::time::Instant> = None;
    // When the Act frames were last worked out. A streamed frame triggers it
    // only if the last was long enough ago (the first, and every tick, always
    // do): working it out copies the transcript and reads the broker.
    let mut act_looked: Option<tokio::time::Instant> = None;
    // A frame or a tick has been handled.
    let mut woke = false;
    loop {
        // The opening replay is queued once the frames the attach was opened
        // with (all in `rx` before this task started) are read and the Act
        // frames were worked out once: say so, once, if the primary asked.
        if replay_end && woke && (view.is_none() || act_looked.is_some()) && rx.is_empty() {
            replay_end = false;
            if out
                .try_send(UplinkFrame::ReplayEnd {
                    id: reply_id.clone(),
                })
                .is_err()
            {
                note_dropped("a replay end (the uplink's queue is full)");
            }
        }
        let frame: Option<ServerMsg> = if attach {
            tokio::select! {
                m = rx.recv() => match m {
                    Some(m) => Some(m),
                    None => break,
                },
                _ = recheck.tick() => None,
                // A sharing change (a keep, a new mark, the setting) is looked at
                // at once, not at the next tick.
                _ = changes.changed() => None,
                // The primary asks for what holds now: a tick, then the end
                // marker again once its frames are queued.
                Some(()) = async {
                    match looks.as_mut() {
                        Some(l) => l.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    replay_end = true;
                    None
                }
            }
        } else {
            let left = ROUTED_TTL.saturating_sub(started.elapsed());
            match tokio::time::timeout(left, rx.recv())
                .await
                .unwrap_or_default()
            {
                Some(m) => Some(m),
                None => break,
            }
        };
        woke = true;
        if let Some(tag) = attach_tag.as_deref() {
            // Still shareable? (Every frame and every tick.)
            let registry = dispatch.focus_registry();
            let withdrawn = {
                let mut sh = lock_shared(&shared);
                sh.forwarder.refresh_registry(&registry);
                (!sh.forwarder.attach_allowed(tag)).then(|| sh.forwarder.stays_on_host_refusal(tag))
            };
            if let Some(refusal) = withdrawn {
                if let Some(msg) = refusal {
                    let _ = out.try_send(UplinkFrame::Reply {
                        id: reply_id.clone(),
                        msg,
                    });
                }
                break;
            }
            // A gap: say so once there is room, and end the read. With no room
            // for `ROUTED_TTL`, end it without a frame.
            if let Some(since) = gap_since {
                let sent = {
                    let sh = lock_shared(&shared);
                    sh.forwarder.attach_refusal(tag, AttachRefusal::Resync)
                }
                .is_none_or(|msg| {
                    out.try_send(UplinkFrame::Reply {
                        id: reply_id.clone(),
                        msg,
                    })
                    .is_ok()
                });
                if sent || since.elapsed() >= ROUTED_TTL {
                    break;
                }
                continue;
            }
        }
        let Some(m) = frame else {
            // A tick: the questions, stalls and gate may have changed with no frame.
            if let (Some(v), Some(tag)) = (&view, attach_tag.as_deref()) {
                act_looked = Some(tokio::time::Instant::now());
                send_act_frames(&mut act_view, v, &dispatch, &shared, &out, &reply_id, tag);
            }
            continue;
        };
        let is_refusal = matches!(m, ServerMsg::Error { .. } | ServerMsg::Withheld { .. });
        let registry = dispatch.focus_registry();
        let filtered = {
            let mut sh = lock_shared(&shared);
            sh.forwarder.refresh_registry(&registry);
            sh.forwarder.reply(m)
        };
        if let Some(m) = filtered {
            // A refusal in place of a frame (`resync`) ends the attach.
            let ends_attach = attach && matches!(m, ServerMsg::SessionAttachRefused { .. });
            if out
                .try_send(UplinkFrame::Reply {
                    id: reply_id.clone(),
                    msg: m,
                })
                .is_err()
            {
                note_dropped("a routed reply (the uplink's queue is full)");
                if attach {
                    gap_since = Some(tokio::time::Instant::now());
                }
            } else if ends_attach {
                break;
            }
        }
        // A refusal ends the read: nothing more will be asked of it.
        if is_refusal || is_refused {
            break;
        }
        // After the snapshot a new attach starts with, then at most once per
        // `ACT_FRAMES_MIN_GAP` of streamed frames, and every tick: what changed
        // in the questions, the stalls and the gate.
        if let (Some(v), Some(tag)) = (&view, attach_tag.as_deref()) {
            if act_looked.is_some_and(|t| t.elapsed() < ACT_FRAMES_MIN_GAP) {
                continue;
            }
            act_looked = Some(tokio::time::Instant::now());
            send_act_frames(&mut act_view, v, &dispatch, &shared, &out, &reply_id, tag);
        }
    }
    dispatch.close_routed(&key);
}

/// The least time between two workings-out of the Act frames that streamed
/// frames trigger (a tick always does).
const ACT_FRAMES_MIN_GAP: Duration = Duration::from_millis(500);

/// Send the Act tier's attach frames that changed since the last time: each
/// goes through the forwarder like any reply (redacted, capped, stamped).
fn send_act_frames(
    view: &mut AttachView,
    attach: &ActAttach,
    dispatch: &LocalDispatch,
    shared: &Arc<Mutex<Shared>>,
    out: &mpsc::Sender<UplinkFrame>,
    reply_id: &str,
    tag: &str,
) {
    let turns = dispatch.recent_turns(tag, crate::ipc::stream_json::SCROLLBACK_TURNS);
    let held = dispatch.held_approvals(tag);
    let endings = dispatch.recent_endings(tag);
    let host_name = lock_shared(shared).forwarder.host().to_string();
    let relay = &attach.relay;
    // The registry is read before the lock, as everywhere else.
    let registry = dispatch.focus_registry();
    // Cards and the approvals gate only for an attach that asked for them, from
    // a device that holds an accepted key here (its kind is from that record).
    let cards = attach.cards.then(|| {
        let mut sh = lock_shared(shared);
        sh.forwarder.refresh_registry(&registry);
        let gate = device_approval_gate(relay, &sh.forwarder, tag, &attach.device_id);
        let device_kind = match relay.standing(&attach.device_id) {
            acceptances::Standing::Accepted { kind, .. } => kind,
            _ => crate::ipc::devices::DeviceKind::Iphone,
        };
        attach_view::CardsInput { device_kind, gate }
    });
    let frames = attach_view::project(&ViewInput {
        tag,
        turns: &turns,
        held: &held,
        endings: &endings,
        gate_open: relay.device_gate(tag),
        host_name: &host_name,
        cards,
    });
    // Which cards are offered now (none while the gate is closed): the others
    // stop counting for a signed Allow.
    if attach.cards {
        match cards {
            Some(c) if c.gate == ApprovalsGate::Open => {
                relay.note_gate_open(tag, &attach.device_id, attach.seq)
            }
            _ => relay.withdraw_offers(tag, &attach.device_id),
        }
        let present: std::collections::HashSet<String> = frames
            .iter()
            .filter_map(|(_, m)| match m {
                ServerMsg::SessionApprovalCard { card, .. } => Some(card.card_id.clone()),
                _ => None,
            })
            .collect();
        relay.note_cards_present(tag, &attach.device_id, attach.seq, &present);
        // A card this attach's view counts as sent but its record lacks (the
        // record was wiped from the executor side) is sent again, so it is
        // recorded again; never silence. A card given up on stays given up.
        if cards.is_some_and(|c| c.gate == ApprovalsGate::Open) {
            for (_, m) in &frames {
                if let ServerMsg::SessionApprovalCard { card, .. } = m {
                    if !view.is_given_up(&card.card_id)
                        && !relay.attach_holds(tag, &attach.device_id, attach.seq, &card.card_id)
                    {
                        view.forget(m);
                    }
                }
            }
        }
    }
    for msg in view.changed(frames) {
        let sent = match msg {
            ServerMsg::SessionApprovalCard { .. } => {
                lock_shared(shared).forwarder.card_reply(msg.clone())
            }
            _ => lock_shared(shared).forwarder.reply(msg.clone()),
        };
        let delivery = match sent {
            Some(m) => {
                let queued = out
                    .try_send(UplinkFrame::Reply {
                        id: reply_id.to_string(),
                        msg: m,
                    })
                    .is_ok();
                if let (true, ServerMsg::SessionApprovalCard { card, .. }) = (queued, &msg) {
                    relay.note_card_offered(tag, &attach.device_id, attach.seq, &card.card_id);
                }
                if queued {
                    Delivery::Queued
                } else {
                    Delivery::QueueFull
                }
            }
            None => Delivery::Withheld,
        };
        match after(&msg, delivery) {
            AfterDelivery::Done => {}
            // Not sent: send it again on the next look.
            AfterDelivery::Again => view.forget(&msg),
            AfterDelivery::GiveUp => {
                view.give_up(&msg);
                relay.cards_withheld.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// What became of one frame of the Act tier on its way up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Delivery {
    Queued,
    /// The uplink's queue had no room.
    QueueFull,
    /// The forwarder gave it to no one.
    Withheld,
}

/// What the attach does next about a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AfterDelivery {
    Done,
    /// Offer it again at the next look.
    Again,
    /// A card that is never offered: counted once, not looked at again for as
    /// long as the card lasts.
    GiveUp,
}

/// Decide what follows `delivery` of `msg`.
///
/// A card the forwarder withheld for a reason that can pass (the focus closed
/// between the gate and here, so the next look may offer it) is looked at
/// again. One that fails [`card_safe`](crate::approvals::device::card_safe)
/// never will pass: it is given up on for its lifetime (it is forgotten with
/// the card, so a card that goes and returns is judged afresh), not tried every
/// second for ever. Any other frame the forwarder withheld has nothing to retry.
fn after(msg: &ServerMsg, delivery: Delivery) -> AfterDelivery {
    match (delivery, msg) {
        (Delivery::Queued, _) => AfterDelivery::Done,
        (Delivery::QueueFull, _) => AfterDelivery::Again,
        (Delivery::Withheld, ServerMsg::SessionApprovalCard { card, .. }) => {
            if crate::approvals::device::card_safe(card) {
                AfterDelivery::Again
            } else {
                AfterDelivery::GiveUp
            }
        }
        (Delivery::Withheld, _) => AfterDelivery::Done,
    }
}

#[path = "uplink_perri.rs"]
mod perri_device;
pub(crate) use perri_device::device_perri_gate;

#[path = "uplink_sessions.rs"]
mod sessions_device;

#[cfg(test)]
#[path = "uplink_push_facts_tests.rs"]
mod push_facts_tests;

#[cfg(test)]
#[path = "uplink_decision_gate_tests.rs"]
mod decision_gate_tests;

#[cfg(test)]
#[path = "uplink_perri_gate_tests.rs"]
mod perri_gate_tests;

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "nostromo://pair?v=1&host=10.0.0.5&port=47101&code=123456";

    #[test]
    fn a_relayed_link_is_rebuilt_with_only_this_satellites_pin() {
        let forged = format!("{BASE}&fp=FORGED");
        assert_eq!(
            relayed_pair_link(&forged, "123456", Some("sha256/MINE")).as_deref(),
            Some(format!("{BASE}&fp=MINE").as_str())
        );
        assert_eq!(
            relayed_pair_link(BASE, "123456", None).as_deref(),
            Some(BASE)
        );
        // Rebuilt in the fixture's order whatever order it came in.
        assert_eq!(
            relayed_pair_link(
                "nostromo://pair?code=123456&port=47101&host=10.0.0.5&v=1",
                "123456",
                None
            )
            .as_deref(),
            Some(BASE)
        );
    }

    #[test]
    fn the_fixture_link_is_reproduced_byte_for_byte() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/tls/pair-link-with-fp.json"
        ))
        .unwrap();
        let url = fixture["url"].as_str().unwrap();
        let pin = fixture["pin"].as_str().unwrap();
        assert_eq!(
            relayed_pair_link(url, "123456", Some(pin)).as_deref(),
            Some(url)
        );
    }

    // Kills: "names compared without decoding", "unknown parameter passed through".
    #[test]
    fn a_hostile_link_is_dropped_on_an_unpinned_link() {
        for bad in [
            format!("{BASE}&f%70=FORGED"),
            format!("{BASE}&%66p=FORGED"),
            format!("{BASE}&%66%70=FORGED"),
            format!("{BASE}&FP=FORGED"),
            format!("{BASE}&fp=A&fp=B"),
            format!("{BASE}&fp="),
            format!("{BASE}&fp=FORGED"),
            format!("{BASE}&extra=1"),
            format!("{BASE}#fp=FORGED"),
            format!("{BASE}&code=123456"),
            format!("{BASE}&"),
            format!("{BASE}&%zz=1"),
            "nostromo://evil@pair?v=1&host=10.0.0.5&port=47101&code=123456".into(),
            "https://pair?v=1&host=10.0.0.5&port=47101&code=123456".into(),
            "NOSTROMO://pair?v=1&host=10.0.0.5&port=47101&code=123456".into(),
            "nostromo://pair/x?v=1&host=10.0.0.5&port=47101&code=123456".into(),
            "nostromo://pair?v=2&host=10.0.0.5&port=47101&code=123456".into(),
            "nostromo://pair?v=1&host=10.0.0.5/x&port=47101&code=123456".into(),
            "nostromo://pair?v=1&host=&port=47101&code=123456".into(),
            "nostromo://pair?v=1&host=10.0.0.5&port=0&code=123456".into(),
            "nostromo://pair?v=1&host=10.0.0.5&port=65536&code=123456".into(),
            "nostromo://pair?v=1&host=10.0.0.5&port=47101&code=12345".into(),
            "nostromo://pair?v=1&host=10.0.0.5&port=47101&code=654321".into(),
            "nostromo://pair?v=1&host=10.0.0.5&port=47101".into(),
        ] {
            assert_eq!(relayed_pair_link(&bad, "123456", None), None, "{bad}");
        }
    }

    #[test]
    fn a_pinned_link_ignores_one_primary_fp_but_drops_anything_else_odd() {
        let mine = Some("sha256/MINE");
        let want = format!("{BASE}&fp=MINE");
        for ok in [format!("{BASE}&f%70=FORGED"), format!("{BASE}&fp=")] {
            assert_eq!(
                relayed_pair_link(&ok, "123456", mine).as_deref(),
                Some(want.as_str()),
                "{ok}"
            );
        }
        for bad in [
            format!("{BASE}&FP=FORGED"),
            format!("{BASE}&fp=A&fp=B"),
            format!("{BASE}&fp=A&f%70=B"),
            format!("{BASE}&extra=1"),
            format!("{BASE}#fp=FORGED"),
        ] {
            assert_eq!(relayed_pair_link(&bad, "123456", mine), None, "{bad}");
        }
    }

    // Kills: "no delay after 4002".
    #[tokio::test(start_paused = true)]
    async fn the_reconnect_loop_waits_a_moment_after_close_4002() {
        let starts = Arc::new(Mutex::new(Vec::<tokio::time::Instant>::new()));
        let seen = Arc::clone(&starts);
        let script = Arc::new(Mutex::new(VecDeque::from(vec![
            SessionEnd::Failed("x".into()),
            SessionEnd::TokenReplaced,
            SessionEnd::TokenReplaced,
        ])));
        let live = paused_live(&Arc::new(AtomicU64::new(0)));
        let task = tokio::spawn(async move {
            reconnect_loop(
                move || {
                    seen.lock().unwrap().push(tokio::time::Instant::now());
                    let next = script.lock().unwrap().pop_front();
                    async move { next.unwrap_or(SessionEnd::Parked) }
                },
                &live,
                TEST_SLACK,
            )
            .await
        });
        tokio::time::sleep(Duration::from_secs(3)).await;
        task.abort();
        let starts = starts.lock().unwrap();
        let gaps: Vec<u128> = starts
            .windows(2)
            .map(|w| (w[1] - w[0]).as_millis())
            .collect();
        // 1 s after the failure, then 250 ms after each 4002 (never at once).
        assert_eq!(gaps, [1000, 250, 250], "{gaps:?}");
    }
    use crate::ipc::devices::DeviceSummary;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn relay_pair(
        local: SatelliteAdmin,
    ) -> (
        Arc<UplinkRelay>,
        mpsc::Receiver<UplinkFrame>,
        LocalTx,
        mpsc::UnboundedReceiver<ServerMsg>,
    ) {
        let relay = UplinkRelay::new(local);
        let (up_tx, up_rx) = mpsc::channel(64);
        relay.set_up(Some(up_tx));
        let (tx, rx) = mpsc::unbounded_channel();
        (relay, up_rx, tx, rx)
    }

    fn level(relay: &UplinkRelay, l: SatelliteAdmin) {
        relay.from_primary(ServerMsg::DeviceAdminLevel {
            level: l,
            pair_from: vec![],
        });
    }

    #[test]
    fn a_verb_goes_up_with_its_own_id_and_origin_and_the_answer_comes_back_under_the_original() {
        let (relay, mut up, tx, mut rx) = relay_pair(SatelliteAdmin::Full);
        level(&relay, SatelliteAdmin::Full);
        relay.relay_verb(
            ClientMsg::DevicePairStart {
                request_id: "mine".into(),
                name_hint: None,
                satellite: None,
                admin: None,
                egress: None,
                origin: Some("forged".into()),
            },
            "conn-1",
            &tx,
        );
        let UplinkFrame::Client {
            msg: ClientMsg::DevicePairStart {
                request_id, origin, ..
            },
        } = up.try_recv().unwrap()
        else {
            panic!("expected a relayed DevicePairStart")
        };
        assert_ne!(request_id, "mine");
        assert_eq!(
            origin.as_deref(),
            Some("conn-1"),
            "the origin is ours, never the client's"
        );
        relay.from_primary(ServerMsg::DevicePairing {
            request_id,
            pairing_id: "p1".into(),
            code: "123456".into(),
            server_url: "nostromo://pair?v=1&host=h&port=1&code=123456".into(),
            expires_at: chrono::Utc::now(),
            server_fingerprint: None,
        });
        match rx.try_recv().unwrap() {
            ServerMsg::DevicePairing { request_id, .. } => assert_eq!(request_id, "mine"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn with_the_uplink_down_a_verb_is_refused_at_once() {
        let relay = UplinkRelay::new(SatelliteAdmin::Full);
        let (tx, mut rx) = mpsc::unbounded_channel();
        relay.relay_verb(
            ClientMsg::DeviceList {
                request_id: "r".into(),
            },
            "c",
            &tx,
        );
        match rx.try_recv().unwrap() {
            ServerMsg::DeviceAdminError { request_id, reason } => {
                assert_eq!(
                    (request_id.as_str(), reason.as_str()),
                    ("r", SERVER_UNREACHABLE)
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn dropping_the_uplink_tells_every_open_pairing_connection_lost() {
        let (relay, mut up, tx, mut rx) = relay_pair(SatelliteAdmin::Full);
        relay.relay_verb(
            ClientMsg::DevicePairStart {
                request_id: "a".into(),
                name_hint: None,
                satellite: None,
                admin: None,
                egress: None,
                origin: None,
            },
            "c",
            &tx,
        );
        let UplinkFrame::Client {
            msg: ClientMsg::DevicePairStart { request_id, .. },
        } = up.try_recv().unwrap()
        else {
            panic!()
        };
        relay.from_primary(ServerMsg::DevicePairing {
            request_id,
            pairing_id: "p9".into(),
            code: "123456".into(),
            server_url: "nostromo://pair?v=1&host=h&port=1&code=123456".into(),
            expires_at: chrono::Utc::now(),
            server_fingerprint: None,
        });
        let _ = rx.try_recv().unwrap();
        relay.set_up(None);
        match rx.try_recv().unwrap() {
            ServerMsg::DevicePairOutcome {
                pairing_id,
                outcome,
                ..
            } => {
                assert_eq!(pairing_id, "p9");
                assert_eq!(
                    outcome,
                    crate::ipc::devices::PairOutcomeKind::ConnectionLost
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_local_narrowing_lowers_the_level_and_the_verbs_it_allows() {
        let (relay, mut up, tx, mut rx) = relay_pair(SatelliteAdmin::ReadOnly);
        let (sub_tx, mut sub_rx) = mpsc::unbounded_channel();
        relay.subscribe_devices("s", &sub_tx);
        level(&relay, SatelliteAdmin::Full);
        match sub_rx.try_recv().unwrap() {
            ServerMsg::DeviceAdminLevel { level, .. } => {
                assert_eq!(level, SatelliteAdmin::ReadOnly, "the lower of the two");
            }
            other => panic!("{other:?}"),
        }
        relay.relay_verb(
            ClientMsg::DeviceRevoke {
                request_id: "x".into(),
                device: "phone".into(),
            },
            "c",
            &tx,
        );
        assert!(up.try_recv().is_err(), "nothing was sent up");
        match rx.try_recv().unwrap() {
            ServerMsg::DeviceAdminError { reason, .. } => assert_eq!(reason, NOT_PERMITTED),
            other => panic!("{other:?}"),
        }
        relay.relay_verb(
            ClientMsg::DeviceList {
                request_id: "l".into(),
            },
            "c",
            &tx,
        );
        assert!(matches!(
            up.try_recv().unwrap(),
            UplinkFrame::Client {
                msg: ClientMsg::DeviceList { .. }
            }
        ));
    }

    #[test]
    fn set_admin_and_enrolment_are_never_relayed_at_any_level() {
        let (relay, mut up, tx, mut rx) = relay_pair(SatelliteAdmin::Full);
        level(&relay, SatelliteAdmin::Full);
        relay.relay_verb(
            ClientMsg::DeviceSetAdmin {
                request_id: "a".into(),
                host: "kobe".into(),
                admin: SatelliteAdmin::Full,
            },
            "c",
            &tx,
        );
        relay.relay_verb(
            ClientMsg::DevicePairStart {
                request_id: "b".into(),
                name_hint: None,
                satellite: Some("x".into()),
                admin: None,
                egress: None,
                origin: None,
            },
            "c",
            &tx,
        );
        assert!(up.try_recv().is_err());
        for _ in 0..2 {
            assert!(matches!(
                rx.try_recv().unwrap(),
                ServerMsg::DeviceAdminError { reason, .. } if reason == NOT_PERMITTED
            ));
        }
    }

    #[test]
    fn an_off_satellite_still_hears_that_it_is_off_and_devices_reach_only_followers() {
        let (relay, _up, _tx, _rx) = relay_pair(SatelliteAdmin::Full);
        let (a_tx, mut a_rx) = mpsc::unbounded_channel();
        let (b_tx, mut b_rx) = mpsc::unbounded_channel();
        relay.subscribe_devices("a", &a_tx);
        level(&relay, SatelliteAdmin::Off);
        assert!(matches!(
            a_rx.try_recv().unwrap(),
            ServerMsg::DeviceAdminLevel {
                level: SatelliteAdmin::Off,
                ..
            }
        ));
        relay.from_primary(ServerMsg::Devices {
            devices: Vec::<DeviceSummary>::new(),
            hosts: vec![],
        });
        assert!(matches!(
            a_rx.try_recv().unwrap(),
            ServerMsg::Devices { .. }
        ));
        // A client that subscribes later is told the retained level and list.
        relay.subscribe_devices("b", &b_tx);
        assert!(matches!(
            b_rx.try_recv().unwrap(),
            ServerMsg::DeviceAdminLevel { .. }
        ));
        assert!(matches!(
            b_rx.try_recv().unwrap(),
            ServerMsg::Devices { .. }
        ));
    }

    #[test]
    fn closing_a_local_client_cancels_its_pairing_upstream() {
        let (relay, mut up, tx, mut rx) = relay_pair(SatelliteAdmin::Full);
        level(&relay, SatelliteAdmin::Full);
        relay.relay_verb(
            ClientMsg::DevicePairStart {
                request_id: "a".into(),
                name_hint: None,
                satellite: None,
                admin: None,
                egress: None,
                origin: None,
            },
            "conn-1",
            &tx,
        );
        let UplinkFrame::Client {
            msg: ClientMsg::DevicePairStart { request_id, .. },
        } = up.try_recv().unwrap()
        else {
            panic!()
        };
        relay.from_primary(ServerMsg::DevicePairing {
            request_id,
            pairing_id: "p1".into(),
            code: "123456".into(),
            server_url: "nostromo://pair?v=1&host=h&port=1&code=123456".into(),
            expires_at: chrono::Utc::now(),
            server_fingerprint: None,
        });
        let _ = rx.try_recv();
        relay.drop_connection("conn-1");
        match up.try_recv().unwrap() {
            UplinkFrame::Client {
                msg:
                    ClientMsg::DevicePairCancel {
                        pairing_id, origin, ..
                    },
            } => {
                assert_eq!(pairing_id, "p1");
                assert_eq!(origin.as_deref(), Some("conn-1"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_tag_key_is_created_once_with_mode_0600_and_reloaded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("uplink-tag-key");
        let a = load_or_create_tag_key(&path).unwrap();
        let b = load_or_create_tag_key(&path).unwrap();
        assert_eq!(a, b);
        assert_ne!(a, [0u8; 32]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        std::fs::write(&path, b"short").unwrap();
        assert!(
            load_or_create_tag_key(&path).is_err(),
            "never a default key"
        );
    }

    // ── the egress filter ────────────────────────────────────────────────────

    fn key() -> [u8; 32] {
        [7u8; 32]
    }

    fn forwarder(egress: Egress) -> Forwarder {
        Forwarder::new(
            "kobe".into(),
            egress,
            key(),
            SensitiveTags::default(),
            vec!["admin-portal".into(), "referral-monitor".into()],
            None,
        )
    }

    // ── agent visuals: a Show on the satellite ───────────────────────────────

    fn picture_store() -> (
        tempfile::TempDir,
        Arc<crate::visuals::store::VisualStore>,
        crate::visuals::store::VisualMeta,
    ) {
        use crate::visuals::encode::{Encoded, Media};
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::visuals::store::VisualStore::open(
            dir.path().join("v"),
        ));
        let meta = store
            .offer(
                "coordinator",
                1,
                &Encoded {
                    width: 2,
                    height: 2,
                    media: Media::Png,
                    bytes: vec![0x89, b'P', b'N', b'G', 1, 2, 3, 4],
                },
            )
            .unwrap();
        (dir, store, meta)
    }

    fn show_forwarder(
        egress: Egress,
        share: bool,
        store: &Arc<crate::visuals::store::VisualStore>,
    ) -> Forwarder {
        let mut f = forwarder(egress)
            .with_share_transcripts(true)
            .with_visuals(share, Arc::clone(store));
        f.refresh_registry(&[
            focus("coordinator", "/code/blog"),
            focus("cody-phi", "/code/admin-portal"),
        ]);
        f
    }

    const SHOW_ID: &str = "s_3q2LxV0dQ6m8f1Zt4bKc9A";

    fn reason(msg: Option<ServerMsg>) -> crate::ipc::visual_wire::VisualUnavailableReason {
        match msg {
            Some(ServerMsg::VisualUnavailable { reason, host, .. }) => {
                assert_eq!(host.as_deref(), Some("kobe"));
                reason
            }
            other => panic!("expected visual_unavailable, got {other:?}"),
        }
    }

    #[test]
    fn a_show_is_answered_with_the_stored_picture_stamped_with_this_host() {
        let (_d, store, meta) = picture_store();
        let f = show_forwarder(Egress::Personal, true, &store);
        match f.visual_answer("coordinator", &meta.visual_id, SHOW_ID) {
            Some(ServerMsg::VisualData {
                host,
                tag,
                visual_id,
                show_id,
                media_type,
                width,
                height,
                data,
            }) => {
                assert_eq!(host.as_deref(), Some("kobe"));
                assert_eq!(
                    (tag.as_str(), visual_id.as_str(), show_id.as_str()),
                    ("coordinator", meta.visual_id.as_str(), SHOW_ID)
                );
                assert_eq!(media_type, crate::ipc::act::images::ImageMediaType::Png);
                assert_eq!((width, height), (2, 2));
                assert_eq!(data, "iVBORwECAwQ=");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_show_says_why_not_in_order_kept_then_pictures_off_then_expired() {
        use crate::ipc::visual_wire::VisualUnavailableReason as Why;
        let (_d, store, meta) = picture_store();
        // A focus in a protected repository, an unknown one and an opaque id: kept.
        let f = show_forwarder(Egress::Personal, true, &store);
        for tag in ["cody-phi", "never-heard-of", "focus-0123abcd"] {
            assert_eq!(
                reason(f.visual_answer(tag, &meta.visual_id, SHOW_ID)),
                Why::Kept,
                "{tag}"
            );
        }
        // Kept is judged before the picture switch.
        let off = show_forwarder(Egress::Personal, false, &store);
        assert_eq!(
            reason(off.visual_answer("cody-phi", &meta.visual_id, SHOW_ID)),
            Why::Kept
        );
        assert_eq!(
            reason(off.visual_answer("coordinator", &meta.visual_id, SHOW_ID)),
            Why::PicturesOff
        );
        // A picture this Mac does not hold for that focus: expired.
        let f = show_forwarder(Egress::Personal, true, &store);
        assert_eq!(
            reason(f.visual_answer("coordinator", "v_AAAAAAAAAAAAAAAAAAAAAA", SHOW_ID)),
            Why::Expired
        );
        // A picture of another focus is not handed out under this one.
        let mut f2 = show_forwarder(Egress::Personal, true, &store);
        f2.refresh_registry(&[
            focus("coordinator", "/code/blog"),
            focus("other", "/code/blog"),
        ]);
        assert_eq!(
            reason(f2.visual_answer("other", &meta.visual_id, SHOW_ID)),
            Why::Expired
        );
        // No transcripts shared: kept.
        let no_transcripts =
            show_forwarder(Egress::Personal, true, &store).with_share_transcripts(false);
        assert_eq!(
            reason(no_transcripts.visual_answer("coordinator", &meta.visual_id, SHOW_ID)),
            Why::Kept
        );
        // A forwarder with no picture access answers pictures_off.
        let mut bare = forwarder(Egress::Personal);
        bare.refresh_registry(&[focus("coordinator", "/code/blog")]);
        assert_eq!(
            reason(bare.visual_answer("coordinator", &meta.visual_id, SHOW_ID)),
            Why::PicturesOff
        );
    }

    #[test]
    fn a_work_host_answers_no_show_and_the_generic_reply_never_carries_one() {
        let (_d, store, meta) = picture_store();
        let work = show_forwarder(Egress::Work, true, &store);
        assert!(work
            .visual_answer("coordinator", &meta.visual_id, SHOW_ID)
            .is_none());
        let f = show_forwarder(Egress::Personal, true, &store);
        let data = f
            .visual_answer("coordinator", &meta.visual_id, SHOW_ID)
            .unwrap();
        assert!(
            f.reply(data.clone()).is_none(),
            "the generic reply path carries no picture"
        );
        assert!(f.visual_reply(data.clone()).is_some());
        assert!(work.visual_reply(data).is_none());
        assert!(f.visual_reply(ServerMsg::Pong).is_none());
    }

    #[test]
    fn a_show_is_a_routable_read_for_a_shareable_focus_only() {
        let (_d, store, _meta) = picture_store();
        let f = show_forwarder(Egress::Personal, true, &store);
        let show = |tag: &str| ClientMsg::VisualShow {
            host: None,
            tag: tag.into(),
            visual_id: "v_AAAAAAAAAAAAAAAAAAAAAA".into(),
            show_id: SHOW_ID.into(),
        };
        assert!(is_routable_read(&show("coordinator")));
        assert!(f.request_allowed(&show("coordinator")));
        assert!(!f.request_allowed(&show("cody-phi")));
    }

    #[test]
    fn the_flag_is_down_on_entry_and_after_every_exit() {
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let visuals = UplinkVisuals {
            primary_shows_visuals: Arc::clone(&flag),
            store: picture_store().1,
            share_pictures: true,
        };
        let guard = VisualsFlagGuard::new(Some(&visuals));
        assert!(!flag.load(Ordering::SeqCst));
        guard.raise();
        assert!(flag.load(Ordering::SeqCst));
        drop(guard);
        assert!(!flag.load(Ordering::SeqCst));
    }

    fn job(id: &str, repo: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id, "state": "awaiting", "title": "MARKER-title", "repo": repo,
            "question": "MARKER-question", "plan_path": "/MARKER/plan.md",
            "activity": "gate_hold",
        })
    }

    fn jobs_msg(jobs: Vec<serde_json::Value>) -> ServerMsg {
        serde_json::from_value(serde_json::json!({
            "type": "mother_jobs", "jobs": jobs,
        }))
        .unwrap()
    }

    fn focus(tag: &str, path: &str) -> crate::ipc::protocol::FocusMeta {
        serde_json::from_value(serde_json::json!({
            "tag": tag, "display_name": "MARKER-name", "agent_name": "cody",
            "is_built_in": false, "project_path": path,
        }))
        .unwrap()
    }

    #[test]
    fn a_work_satellites_frames_carry_its_host_and_none_of_its_text() {
        let mut f = forwarder(Egress::Work);
        let out = f
            .publish(jobs_msg(vec![job("0123456789abcdef", "/code/billing")]))
            .expect("a metadata job list is published");
        let json = serde_json::to_string(&out).unwrap();
        assert!(!json.contains("MARKER"), "{json}");
        assert_eq!(server_msg_host(&out), Some(Some("kobe")));
        // Whatever it sends, the primary's own check accepts.
        let record = SatelliteRecord {
            name: "kobe".into(),
            egress: Egress::Work,
        };
        assert!(ingest_from_satellite(&record, out, &SensitiveTags::default()).is_ok());
    }

    #[test]
    fn nothing_administrative_or_host_less_is_ever_published() {
        for egress in [Egress::Work, Egress::Personal] {
            let mut f = forwarder(egress);
            let frames: Vec<ServerMsg> = [
                serde_json::json!({"type": "devices", "devices": [], "hosts": []}),
                serde_json::json!({"type": "device_admin_level", "level": "full", "pair_from": ["kobe"]}),
                serde_json::json!({"type": "hosts", "hosts": []}),
                serde_json::json!({"type": "pong"}),
                serde_json::json!({"type": "error", "message": "x"}),
                serde_json::json!({"type": "device_unpaired"}),
                serde_json::json!({"type": "unauthorized", "reason": "role"}),
                serde_json::json!({"type": "device_admin_error", "request_id": "a", "reason": "b"}),
                serde_json::json!({"type": "daemon_reconnected"}),
            ]
            .into_iter()
            .filter_map(|v| serde_json::from_value(v).ok())
            .collect();
            assert!(frames.len() >= 7, "the constructors must decode");
            for m in frames {
                assert!(f.publish(m.clone()).is_none(), "{egress:?} published {m:?}");
            }
        }
    }

    #[test]
    fn a_personal_satellite_keeps_phi_repo_work_and_sensitive_focuses_home() {
        let mut f = forwarder(Egress::Personal);
        // Learn which focus is PHI from the focus list passing through.
        let list = ServerMsg::FocusListResp {
            focuses: vec![
                focus("cody-a", "/code/admin-portal"),
                focus("cody-b", "/code/blog"),
            ],
            host: None,
        };
        let out = f.publish(list).expect("the ordinary focus is published");
        match out {
            ServerMsg::FocusListResp { focuses, host } => {
                assert_eq!(host.as_deref(), Some("kobe"));
                assert_eq!(
                    focuses.iter().map(|f| f.tag.as_str()).collect::<Vec<_>>(),
                    ["cody-b"]
                );
            }
            other => panic!("{other:?}"),
        }
        // A frame about the PHI focus is not sent at all.
        let phi_count = ServerMsg::ApprovalPending {
            tag: "cody-a".into(),
            count: 2,
            host: None,
            devices_may_answer: false,
            agent_class: None,
            repo: None,
            repo_owner: None,
        };
        assert!(f.publish(phi_count).is_none());
        let ok_count = ServerMsg::ApprovalPending {
            tag: "cody-b".into(),
            count: 1,
            host: None,
            devices_may_answer: false,
            agent_class: None,
            repo: None,
            repo_owner: None,
        };
        assert!(f.publish(ok_count).is_some());
        // A Fred count is withheld by the network filter.
        let fred = ServerMsg::ApprovalPending {
            tag: "fred".into(),
            count: 9,
            host: None,
            devices_may_answer: false,
            agent_class: None,
            repo: None,
            repo_owner: None,
        };
        assert!(f.publish(fred).is_none());
        // A PHI job leaves the list; an ordinary one stays, in full.
        let out = f
            .publish(jobs_msg(vec![
                job("aaaaaaaa", "/code/referral-monitor"),
                job("bbbbbbbb", "/code/blog"),
            ]))
            .unwrap();
        match out {
            ServerMsg::MotherJobs { jobs, .. } => {
                assert_eq!(
                    jobs.iter().map(|j| j.id.as_str()).collect::<Vec<_>>(),
                    ["bbbbbbbb"]
                );
                assert_eq!(jobs[0].title, "MARKER-title", "personal sends its text");
            }
            other => panic!("{other:?}"),
        }
    }

    // ── a focus's label and summary on the satellite's way out ───────────────

    const FAKE_GH_TOKEN: &str = "ghp_FAKEfakeFAKEfake0123456789abcd";

    fn focus_text(
        tag: &str,
        path: &str,
        label: &str,
        summary: &str,
    ) -> crate::ipc::protocol::FocusMeta {
        serde_json::from_value(serde_json::json!({
            "tag": tag, "display_name": "Cody", "agent_name": "cody",
            "is_built_in": false, "project_path": path,
            "label": label, "session_summary": summary,
        }))
        .unwrap()
    }

    fn focus_frames_of(meta: &crate::ipc::protocol::FocusMeta) -> Vec<(&'static str, ServerMsg)> {
        vec![
            (
                "FocusCreated",
                ServerMsg::FocusCreated {
                    meta: meta.clone(),
                    host: None,
                },
            ),
            (
                "FocusRegistryUpdated",
                ServerMsg::FocusRegistryUpdated {
                    focuses: vec![meta.clone()],
                    host: None,
                },
            ),
            (
                "FocusListResp",
                ServerMsg::FocusListResp {
                    focuses: vec![meta.clone()],
                    host: None,
                },
            ),
        ]
    }

    fn focuses_of(msg: &ServerMsg) -> Vec<crate::ipc::protocol::FocusMeta> {
        match msg {
            ServerMsg::FocusCreated { meta, .. } => vec![meta.clone()],
            ServerMsg::FocusRegistryUpdated { focuses, .. }
            | ServerMsg::FocusListResp { focuses, .. } => focuses.clone(),
            other => panic!("not a focus frame: {other:?}"),
        }
    }

    #[test]
    fn a_personal_satellite_publishes_a_focus_label_and_summary_redacted_and_bounded() {
        let long_summary = format!("{} and then some", "s".repeat(300));
        let meta = focus_text(
            "cody-b",
            "/code/blog",
            &format!("PROJ-9 {FAKE_GH_TOKEN}"),
            &format!("Line one\nline two {long_summary}"),
        );
        for (frame, msg) in focus_frames_of(&meta) {
            let mut f = forwarder(Egress::Personal);
            let out = f
                .publish(msg)
                .unwrap_or_else(|| panic!("{frame}: not published"));
            assert_eq!(server_msg_host(&out), Some(Some("kobe")), "{frame}");
            let json = serde_json::to_string(&out).unwrap();
            assert!(!json.contains("FAKEfake"), "{frame}: secret leaked: {json}");
            assert!(!json.contains("/code/blog"), "{frame}: path leaked: {json}");
            let m = focuses_of(&out).remove(0);
            let label = m.label.expect("the label is published");
            assert!(label.starts_with("PROJ-9 [redacted"), "{frame}: {label}");
            let summary = m.session_summary.expect("the summary is published");
            assert!(
                summary.starts_with("Line one line two "),
                "{frame}: {summary}"
            );
            assert!(!summary.contains('\n'));
            assert_eq!(
                summary.chars().count(),
                crate::ipc::peer::FOCUS_SUMMARY_MAX_CHARS,
                "{frame}"
            );
            assert!(summary.ends_with('…'), "{frame}");
            assert_eq!(m.tag, "cody-b", "{frame}: an ordinary focus keeps its tag");
        }
    }

    #[test]
    fn a_personal_satellite_publishes_a_short_clean_label_and_summary_unchanged() {
        let meta = focus_text("cody-b", "/code/blog", "PROJ-9", "Refactor the router");
        for (frame, msg) in focus_frames_of(&meta) {
            let out = forwarder(Egress::Personal)
                .publish(msg)
                .unwrap_or_else(|| panic!("{frame}: not published"));
            let m = focuses_of(&out).remove(0);
            assert_eq!(m.label.as_deref(), Some("PROJ-9"), "{frame}");
            assert_eq!(
                m.session_summary.as_deref(),
                Some("Refactor the router"),
                "{frame}"
            );
        }
    }

    #[test]
    fn a_work_satellite_publishes_a_focus_with_no_label_and_no_summary() {
        let meta = focus_text(
            "cody-b",
            "/code/blog",
            "MARKER-label PROJ-9",
            "MARKER-summary",
        );
        let record = SatelliteRecord {
            name: "kobe".into(),
            egress: Egress::Work,
        };
        for (frame, msg) in focus_frames_of(&meta) {
            let out = forwarder(Egress::Work)
                .publish(msg)
                .unwrap_or_else(|| panic!("{frame}: not published"));
            let json = serde_json::to_string(&out).unwrap();
            assert!(!json.contains("MARKER"), "{frame}: {json}");
            assert!(!json.contains("PROJ-9"), "{frame}: {json}");
            assert!(!json.contains("/code/blog"), "{frame}: {json}");
            let m = focuses_of(&out).remove(0);
            assert!(m.label.is_none() && m.session_summary.is_none(), "{frame}");
            assert!(
                ingest_from_satellite(&record, out, &SensitiveTags::default()).is_ok(),
                "{frame}: the primary takes what the work satellite sends"
            );
        }
    }

    #[test]
    fn a_personal_satellite_sends_no_label_or_summary_for_a_sensitive_focus() {
        let tags = SensitiveTags::default();
        tags.mark_tag("cody-secret-title");
        let meta = focus_text(
            "cody-secret-title",
            "/code/blog",
            "LABEL-SECRET",
            "SUMMARY-SECRET",
        );
        for (frame, msg) in focus_frames_of(&meta) {
            let mut f = Forwarder::new(
                "kobe".into(),
                Egress::Personal,
                key(),
                tags.clone(),
                vec![],
                None,
            );
            let out = f
                .publish(msg)
                .unwrap_or_else(|| panic!("{frame}: not published"));
            let json = serde_json::to_string(&out).unwrap();
            assert!(!json.contains("SECRET"), "{frame}: {json}");
            let m = focuses_of(&out).remove(0);
            assert!(m.label.is_none() && m.session_summary.is_none(), "{frame}");
            assert_eq!(m.tag, tags.opaque_tag("cody-secret-title"), "{frame}");
            assert_eq!(m.display_name, "cody", "{frame}");
        }
    }

    #[test]
    fn a_phi_scoped_focus_is_not_published_with_or_without_its_text() {
        let phi = focus_text(
            "cody-a",
            "/code/admin-portal",
            "PHI-LABEL",
            "PHI-SUMMARY secret patient context",
        );
        let ok = focus_text("cody-b", "/code/blog", "PROJ-9", "Refactor the router");
        // Alone: no focus goes out (a list may go out empty).
        for (frame, msg) in focus_frames_of(&phi) {
            let mut f = forwarder(Egress::Personal);
            if let Some(out) = f.publish(msg) {
                assert!(
                    focuses_of(&out).is_empty(),
                    "{frame}: a PHI focus was published: {out:?}"
                );
            }
        }
        // In a list with an ordinary focus: only the ordinary one, with its text.
        for msg in [
            ServerMsg::FocusListResp {
                focuses: vec![phi.clone(), ok.clone()],
                host: None,
            },
            ServerMsg::FocusRegistryUpdated {
                focuses: vec![phi.clone(), ok.clone()],
                host: None,
            },
        ] {
            let mut f = forwarder(Egress::Personal);
            let out = f.publish(msg).expect("the ordinary focus is published");
            let json = serde_json::to_string(&out).unwrap();
            assert!(!json.contains("PHI-"), "{json}");
            let metas = focuses_of(&out);
            assert_eq!(metas.len(), 1);
            assert_eq!(metas[0].tag, "cody-b");
            assert_eq!(metas[0].label.as_deref(), Some("PROJ-9"));
            assert_eq!(
                metas[0].session_summary.as_deref(),
                Some("Refactor the router")
            );
        }
        // A focus replayed after the registry learned it is PHI stays home.
        let mut f = forwarder(Egress::Personal);
        f.refresh_registry(std::slice::from_ref(&phi));
        let created = ServerMsg::FocusCreated {
            meta: phi,
            host: None,
        };
        assert!(f.republish(created).is_none());
    }

    #[test]
    fn a_personal_satellites_routed_focus_list_reply_carries_redacted_bounded_text() {
        let meta = focus_text(
            "cody-b",
            "/code/blog",
            &format!("PROJ-9 {FAKE_GH_TOKEN}"),
            &format!("Line one\nline two {}", "s".repeat(300)),
        );
        let list = ServerMsg::FocusListResp {
            focuses: vec![meta],
            host: None,
        };
        let out = forwarder(Egress::Personal)
            .reply(list)
            .expect("a personal host answers a routed focus list");
        assert_eq!(server_msg_host(&out), Some(Some("kobe")));
        let json = serde_json::to_string(&out).unwrap();
        assert!(!json.contains("FAKEfake"), "{json}");
        assert!(!json.contains("/code/blog"), "{json}");
        let m = focuses_of(&out).remove(0);
        assert!(m.label.as_deref().unwrap().starts_with("PROJ-9 [redacted"));
        let summary = m.session_summary.unwrap();
        assert!(summary.starts_with("Line one line two "), "{summary}");
        assert_eq!(
            summary.chars().count(),
            crate::ipc::peer::FOCUS_SUMMARY_MAX_CHARS
        );
        assert!(summary.ends_with('…'));
    }

    #[test]
    fn a_personal_satellites_routed_focus_list_reply_keeps_clean_text_unchanged() {
        let list = ServerMsg::FocusListResp {
            focuses: vec![focus_text(
                "cody-b",
                "/code/blog",
                "PROJ-9",
                "Refactor the router",
            )],
            host: None,
        };
        let out = forwarder(Egress::Personal).reply(list).unwrap();
        let m = focuses_of(&out).remove(0);
        assert_eq!(m.label.as_deref(), Some("PROJ-9"));
        assert_eq!(m.session_summary.as_deref(), Some("Refactor the router"));
    }

    #[test]
    fn a_routed_focus_list_reply_withholds_sensitive_and_phi_focus_text() {
        let tags = SensitiveTags::default();
        tags.mark_tag("cody-secret-title");
        let f = Forwarder::new(
            "kobe".into(),
            Egress::Personal,
            key(),
            tags.clone(),
            vec!["admin-portal".into()],
            None,
        );
        let list = ServerMsg::FocusListResp {
            focuses: vec![
                focus_text("cody-a", "/code/admin-portal", "PHI-LABEL", "PHI-SUMMARY"),
                focus_text(
                    "cody-secret-title",
                    "/code/blog",
                    "LABEL-SECRET",
                    "SUMMARY-SECRET",
                ),
                focus_text("cody-b", "/code/blog", "PROJ-9", "Refactor the router"),
            ],
            host: None,
        };
        let out = f.reply(list).expect("answered");
        let json = serde_json::to_string(&out).unwrap();
        assert!(!json.contains("PHI-"), "{json}");
        assert!(!json.contains("SECRET"), "{json}");
        let metas = focuses_of(&out);
        assert_eq!(metas.len(), 2, "the PHI focus is gone: {json}");
        assert_eq!(metas[1].label.as_deref(), Some("PROJ-9"));
    }

    #[test]
    fn a_work_satellite_answers_no_routed_focus_list_even_with_text() {
        let list = ServerMsg::FocusListResp {
            focuses: vec![focus_text("cody-b", "/code/blog", "PROJ-9", "summary")],
            host: None,
        };
        assert!(forwarder(Egress::Work).reply(list).is_none());
    }

    // ── the PHI exemption, at the satellite's filter ─────────────────────────

    /// A personal satellite's forwarder, built the way the daemon builds it: its
    /// PHI list comes from the `[uplink]` table through `satellite_setup`.
    fn forwarder_from_uplink_table(extra_keys: &str) -> Forwarder {
        let cfg: crate::config::Config = toml::from_str(&format!(
            "host_name = \"kobe\"\n[uplink]\nurl = \"ws://primary.example:47101\"\negress = \"personal\"\n{extra_keys}\n"
        ))
        .unwrap();
        let setup = cfg.satellite_setup().unwrap();
        Forwarder::new(
            setup.host.clone(),
            setup.uplink.egress,
            key(),
            SensitiveTags::default(),
            setup.phi_repos,
            None,
        )
    }

    /// The registry every exemption test publishes: one focus per repository.
    fn four_focuses() -> Vec<crate::ipc::protocol::FocusMeta> {
        vec![
            focus("cody-ap", "/code/admin-portal"),
            focus("cody-rm", "/code/referral-monitor"),
            focus("cody-ledger", "/code/ledger"),
            focus("cody-blog", "/code/blog"),
        ]
    }

    /// The focus tags that survive publishing the four-focus registry.
    fn published_focus_tags(f: &mut Forwarder) -> Vec<String> {
        let list = ServerMsg::FocusListResp {
            focuses: four_focuses(),
            host: None,
        };
        match f.publish(list).expect("the ordinary focus is published") {
            ServerMsg::FocusListResp { focuses, .. } => {
                focuses.into_iter().map(|m| m.tag).collect()
            }
            other => panic!("{other:?}"),
        }
    }

    fn count_is_published(f: &mut Forwarder, tag: &str) -> bool {
        f.publish(ServerMsg::ApprovalPending {
            tag: tag.into(),
            count: 1,
            host: None,
            devices_may_answer: false,
            agent_class: None,
            repo: None,
            repo_owner: None,
        })
        .is_some()
    }

    fn published_job_ids(f: &mut Forwarder) -> Vec<String> {
        let out = f
            .publish(jobs_msg(vec![
                job("aaaaaaaa", "/code/admin-portal"),
                job("bbbbbbbb", "/code/referral-monitor"),
                job("cccccccc", "/code/ledger"),
                job("dddddddd", "/code/blog"),
            ]))
            .expect("the ordinary job is published");
        match out {
            ServerMsg::MotherJobs { jobs, .. } => jobs.into_iter().map(|j| j.id).collect(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn without_an_exemption_both_built_in_phi_repos_are_withheld() {
        let mut f = forwarder_from_uplink_table("phi_repos = [\"ledger\"]");
        assert_eq!(published_focus_tags(&mut f), ["cody-blog"]);
        assert!(!count_is_published(&mut f, "cody-ap"));
        assert!(!count_is_published(&mut f, "cody-rm"));
        assert!(!count_is_published(&mut f, "cody-ledger"));
        assert!(count_is_published(&mut f, "cody-blog"));
        assert_eq!(published_job_ids(&mut f), ["dddddddd"]);
    }

    #[test]
    fn an_exempted_repo_goes_through_while_an_added_phi_repo_and_the_other_built_in_stay_home() {
        let mut f = forwarder_from_uplink_table(
            "phi_repos = [\"ledger\"]\nphi_repos_exempt = [\"admin-portal\"]",
        );
        // The focus list: admin-portal is now ordinary; ledger and referral-monitor are not.
        assert_eq!(published_focus_tags(&mut f), ["cody-ap", "cody-blog"]);
        // Frames about each focus.
        assert!(count_is_published(&mut f, "cody-ap"));
        assert!(count_is_published(&mut f, "cody-blog"));
        assert!(!count_is_published(&mut f, "cody-rm"));
        assert!(!count_is_published(&mut f, "cody-ledger"));
        // Mother jobs, in full text, by repository.
        assert_eq!(published_job_ids(&mut f), ["aaaaaaaa", "dddddddd"]);
        // Routed reads follow the same scope.
        f.refresh_registry(&four_focuses());
        let attach = |tag: &str| ClientMsg::SessionAttach {
            tag: tag.into(),
            host: None,
            approval_cards: false,
        };
        assert!(f.request_allowed(&attach("cody-ap")));
        assert!(!f.request_allowed(&attach("cody-rm")));
        assert!(!f.request_allowed(&attach("cody-ledger")));
        // And so does the name matching, worktrees included.
        assert!(!f.phi().name_is_phi("admin-portal"));
        assert!(!f.phi().name_is_phi("admin-portal-feat-x"));
        assert!(!f.phi().path_is_phi("/code/admin-portal/src"));
        assert!(f.phi().name_is_phi("referral-monitor-feat-x"));
        assert!(f.phi().name_is_phi("ledger"));
    }

    #[test]
    fn exempting_both_built_ins_leaves_only_the_added_repos_withheld() {
        let mut f = forwarder_from_uplink_table(
            "phi_repos = [\"ledger\"]\nphi_repos_exempt = [\"Admin-Portal\", \"referral-monitor\"]",
        );
        assert_eq!(
            published_focus_tags(&mut f),
            ["cody-ap", "cody-rm", "cody-blog"]
        );
        assert_eq!(
            published_job_ids(&mut f),
            ["aaaaaaaa", "bbbbbbbb", "dddddddd"]
        );
        assert!(!count_is_published(&mut f, "cody-ledger"));
    }

    #[test]
    fn a_name_in_both_phi_repos_and_phi_repos_exempt_is_still_withheld_by_the_satellite() {
        let mut f = forwarder_from_uplink_table(
            "phi_repos = [\"admin-portal\"]\nphi_repos_exempt = [\"admin-portal\"]",
        );
        assert_eq!(published_focus_tags(&mut f), ["cody-ledger", "cody-blog"]);
        assert!(!count_is_published(&mut f, "cody-ap"));
        assert_eq!(published_job_ids(&mut f), ["cccccccc", "dddddddd"]);
    }

    #[test]
    fn publish_topics_narrow_what_is_sent() {
        let mut f = Forwarder::new(
            "kobe".into(),
            Egress::Personal,
            key(),
            SensitiveTags::default(),
            vec![],
            Some(vec![Topic::MotherJobs]),
        );
        assert!(f
            .publish(jobs_msg(vec![job("bbbbbbbb", "/code/blog")]))
            .is_some());
        let count = ServerMsg::ApprovalPending {
            tag: "cody-b".into(),
            count: 1,
            host: None,
            devices_may_answer: false,
            agent_class: None,
            repo: None,
            repo_owner: None,
        };
        assert!(f.publish(count).is_none());
    }

    #[test]
    fn publish_topics_do_not_narrow_the_frames_made_for_paired_devices() {
        use crate::data::perri_decisions::device::PerriDeviceGate;
        use crate::ipc::changes_device::{gate_only, ChangesGate};

        for (egress, gate) in [
            (Egress::Personal, ChangesGate::Off),
            (Egress::Work, ChangesGate::StaysOnHost),
        ] {
            let mut f = Forwarder::new(
                "kobe".into(),
                egress,
                key(),
                SensitiveTags::default(),
                vec![],
                Some(vec![Topic::MotherJobs]),
            );
            assert!(
                f.publish(gate_only(None, false, gate)).is_some(),
                "{egress:?}: the changes gate"
            );
            let perri = ServerMsg::PerriDeviceState {
                host: None,
                gate: PerriDeviceGate::PerriOff,
                queue_count: 0,
                run: None,
                decisions: vec![],
                updated_at_ms: 1_800_000_000_000,
            };
            // A work Mac publishes no Perri projection, narrowed or not.
            if egress == Egress::Personal {
                assert!(f.publish(perri).is_some(), "perri");
            }
        }
    }

    #[test]
    fn only_a_personal_satellite_answers_and_a_reply_is_stamped_and_phi_free() {
        let work = forwarder(Egress::Work);
        let list = ServerMsg::SessionListResp {
            sessions: vec![],
            host: None,
        };
        assert!(work.reply(list.clone()).is_none());
        let mut personal = forwarder(Egress::Personal);
        match personal.reply(list).expect("a personal reply") {
            ServerMsg::SessionListResp { host, .. } => assert_eq!(host.as_deref(), Some("kobe")),
            other => panic!("{other:?}"),
        }
        personal.refresh_registry(&[
            focus("cody-a", "/code/admin-portal"),
            focus("cody-b", "/code/blog"),
        ]);
        assert!(!personal.request_allowed(&ClientMsg::SessionAttach {
            tag: "cody-a".into(),
            host: None,
            approval_cards: false
        }));
        assert!(personal.request_allowed(&ClientMsg::SessionAttach {
            tag: "cody-b".into(),
            host: None,
            approval_cards: false
        }));
        assert!(
            !personal.request_allowed(&ClientMsg::SessionAttach {
                tag: "cody-unknown".into(),
                host: None,
                approval_cards: false
            }),
            "an unknown tag is refused"
        );
    }

    const GH: &str = "ghp_a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8";

    fn turns_frame(tag: &str, content: &str) -> ServerMsg {
        ServerMsg::SessionTurns {
            tag: tag.into(),
            turns: vec![crate::ipc::stream_json::Turn {
                id: "t0".into(),
                user_input: "hi".into(),
                timestamp: None,
                blocks: vec![crate::ipc::stream_json::TurnBlock::ToolResult {
                    content: content.into(),
                    is_error: false,
                    tool_use_id: None,
                    ts: None,
                    parent_tool_use_id: None,
                }],
                is_complete: true,
                origin: None,
                user_parts: Vec::new(),
                sent_from: None,
                image_count: 0,
            }],
            host: None,
        }
    }

    #[test]
    fn a_transcript_reply_is_stamped_and_chat_safe() {
        let mut f = forwarder(Egress::Personal);
        f.refresh_registry(&[focus("cody-b", "/code/blog")]);
        let out = f
            .reply(turns_frame(
                "cody-b",
                &format!("key {GH} {}", "p".repeat(40_000)),
            ))
            .expect("a transcript of a shareable focus is answered");
        let json = serde_json::to_string(&out).unwrap();
        assert!(!json.contains(GH), "{json}");
        assert_eq!(server_msg_host(&out), Some(Some("kobe")));
        let ServerMsg::SessionTurns { turns, .. } = &out else {
            panic!("{out:?}")
        };
        let crate::ipc::stream_json::TurnBlock::ToolResult { content, .. } = &turns[0].blocks[0]
        else {
            panic!()
        };
        assert!(content.len() <= crate::ipc::chat_safe::TOOL_OUTPUT_CAP);
        assert!(content.ends_with("[truncated, full output on kobe]"));
        // What the primary will check, it accepts.
        assert!(crate::ipc::chat_safe::is_chat_safe(&out, "kobe"));
        // A transcript of an unknown focus is not answered.
        assert!(f.reply(turns_frame("cody-unknown", "x")).is_none());
    }

    #[test]
    fn a_routed_attach_carries_no_pane_content() {
        let mut f = forwarder(Egress::Personal);
        f.refresh_registry(&[focus("cody-b", "/code/blog")]);
        let pane = ServerMsg::PaneContent {
            tag: "cody-b".into(),
            pane_id: "p".into(),
            content: crate::ipc::protocol::PaneContentWire::Text { text: "hi".into() },
            freshness: None,
            address: None,
            author: None,
        };
        assert!(f.reply(pane).is_none());
    }

    #[test]
    fn a_transcript_or_an_attach_refusal_is_never_published() {
        let mut f = forwarder(Egress::Personal);
        f.refresh_registry(&[focus("cody-b", "/code/blog")]);
        let frames = [
            f.reply(turns_frame("cody-b", "ok")).unwrap(),
            f.attach_refusal("cody-b", AttachRefusal::Busy).unwrap(),
        ];
        for frame in frames {
            assert!(f.publish(frame).is_none());
        }
    }

    #[test]
    fn a_transcript_is_served_only_for_a_known_shareable_focus_on_a_sharing_host() {
        let tags = SensitiveTags::in_memory();
        let make = |egress, share| {
            let mut f = Forwarder::new(
                "kobe".into(),
                egress,
                key(),
                tags.clone(),
                vec!["admin-portal".into()],
                None,
            )
            .with_share_transcripts(share);
            f.refresh_registry(&[
                focus("cody-phi", "/code/admin-portal"),
                focus("cody-b", "/code/blog"),
                focus("cody-s", "/code/blog"),
            ]);
            f
        };
        tags.mark_tag("cody-s");
        let f = make(Egress::Personal, true);
        assert!(f.attach_allowed("cody-b"));
        assert!(!f.attach_allowed("cody-phi"), "a PHI repo");
        assert!(!f.attach_allowed("cody-s"), "a sensitive focus");
        assert!(!f.attach_allowed("cody-unknown"), "an unknown focus");
        assert!(
            !make(Egress::Personal, false).attach_allowed("cody-b"),
            "share_transcripts = false"
        );
        // The refusal names the host and focus; a work host answers nothing.
        match f.attach_refusal("cody-b", AttachRefusal::StaysOnHost) {
            Some(ServerMsg::SessionAttachRefused {
                tag, host, reason, ..
            }) => assert_eq!(
                (tag.as_str(), host.as_deref(), reason),
                ("cody-b", Some("kobe"), AttachRefusal::StaysOnHost)
            ),
            other => panic!("{other:?}"),
        }
        assert!(make(Egress::Work, true)
            .attach_refusal("cody-b", AttachRefusal::StaysOnHost)
            .is_none());
    }

    #[test]
    fn the_reconnect_backoff_doubles_to_a_minute_and_stays() {
        let mut b = BACKOFF_START;
        let mut seen = vec![b.as_secs()];
        for _ in 0..8 {
            b = next_backoff(b);
            seen.push(b.as_secs());
        }
        assert_eq!(seen, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
    }

    #[test]
    fn only_the_six_reads_are_routable() {
        assert!(is_routable_read(&ClientMsg::SessionList { host: None }));
        assert!(is_routable_read(&ClientMsg::FocusList { host: None }));
        assert!(!is_routable_read(&ClientMsg::Ping));
        assert!(!is_routable_read(&ClientMsg::MotherResume {
            job_id: "j".into(),
            answer: "a".into()
        }));
    }

    #[test]
    fn redact_for_network_is_idempotent_so_a_reply_survives_the_primarys_check() {
        let tags = SensitiveTags::default();
        let samples = vec![
            jobs_msg(vec![job("0123456789abcdef", "/code/blog")]),
            ServerMsg::SessionListResp {
                sessions: vec![],
                host: Some("kobe".into()),
            },
            ServerMsg::FocusListResp {
                focuses: vec![focus("cody-a", "/code/blog")],
                host: Some("kobe".into()),
            },
            ServerMsg::ApprovalPending {
                tag: "cody-a".into(),
                count: 3,
                host: None,
                devices_may_answer: false,
                agent_class: None,
                repo: None,
                repo_owner: None,
            },
        ];
        for m in samples {
            let once = crate::ipc::peer::redact_for_network(m, &tags);
            let twice = crate::ipc::peer::redact_for_network(once.clone(), &tags);
            assert_eq!(
                serde_json::to_value(&once).unwrap(),
                serde_json::to_value(&twice).unwrap()
            );
        }
    }

    #[test]
    fn a_routed_read_is_a_network_peer_so_it_never_closes_a_merge_gate() {
        // `SessionAttach` attaches a network peer through `attach_network`.
        assert!(PeerTrust::Routed.is_network());
    }

    #[test]
    fn a_satellite_binds_loopback_only() {
        let lan: std::net::SocketAddr = "0.0.0.0:47100".parse().unwrap();
        assert_eq!(
            crate::config::loopback_only(lan).to_string(),
            "127.0.0.1:47100"
        );
        let lo: std::net::SocketAddr = "127.0.0.1:47101".parse().unwrap();
        assert_eq!(crate::config::loopback_only(lo), lo);
    }

    // ── fix round 1 ──────────────────────────────────────────────────────────

    fn activity(tag: Option<&str>, cwd: Option<&str>) -> ServerMsg {
        let mut v = serde_json::json!({
            "type": "activity", "ts": "2026-01-01T00:00:00Z", "agent": "cody",
            "kind": "tool_use", "summary": "MARKER-summary", "tool_name": "MARKER-tool",
        });
        if let Some(t) = tag {
            v["focus_tag"] = t.into();
        }
        if let Some(c) = cwd {
            v["cwd"] = c.into();
        }
        serde_json::from_value(v).unwrap()
    }

    fn registry_forwarder(egress: Egress) -> Forwarder {
        let mut f = forwarder(egress);
        f.refresh_registry(&[
            focus("cody-a", "/code/admin-portal"),
            focus("cody-b", "/code/blog"),
        ]);
        f
    }

    #[test]
    fn a_personal_satellites_activity_frames_are_judged_by_their_focus_tag_and_cwd() {
        let mut f = registry_forwarder(Egress::Personal);
        assert!(
            f.publish(activity(Some("cody-a"), Some("/code/admin-portal/app")))
                .is_none(),
            "a PHI focus's activity stays home"
        );
        assert!(
            f.publish(activity(Some("ghost"), None)).is_none(),
            "a tag the registry does not hold is not shared"
        );
        assert!(
            f.publish(activity(None, None)).is_none(),
            "an unattributed activity cannot be classified"
        );
        assert!(
            f.publish(activity(Some("cody-b"), Some("/code/admin-portal/app")))
                .is_none(),
            "a cwd inside a PHI repo keeps the frame home whatever tag it claims"
        );
        let out = f
            .publish(activity(Some("cody-b"), Some("/code/blog")))
            .expect("an ordinary focus's activity is published");
        assert_eq!(server_msg_host(&out), Some(Some("kobe")));
    }

    #[test]
    fn every_frame_variant_the_forwarder_can_see_yields_a_tag_or_is_untagged() {
        let tagged = |v: serde_json::Value| -> ServerMsg { serde_json::from_value(v).unwrap() };
        let cases: Vec<(ServerMsg, MsgTag<'_>)> = vec![
            (activity(Some("t1"), None), MsgTag::Tag("t1")),
            (activity(None, None), MsgTag::Missing),
            (
                tagged(serde_json::json!({"type":"approval_pending","tag":"t2","count":1})),
                MsgTag::Tag("t2"),
            ),
            (
                tagged(serde_json::json!({"type":"session_bridge","tag":"t3","connected":true})),
                MsgTag::Tag("t3"),
            ),
            (jobs_msg(vec![]), MsgTag::Untagged),
            (ServerMsg::Pong, MsgTag::Untagged),
            (
                ServerMsg::Error {
                    message: "x".into(),
                },
                MsgTag::Untagged,
            ),
            (
                tagged(serde_json::json!({"type":"focus_registry_updated","focuses":[]})),
                MsgTag::Untagged,
            ),
        ];
        for (msg, want) in &cases {
            assert_eq!(&server_msg_tag(msg), want, "{msg:?}");
        }
    }

    fn shared_for(egress: Egress, tags: &SensitiveTags) -> Shared {
        let forwarder = Forwarder::new(
            "kobe".into(),
            egress,
            key(),
            tags.clone(),
            vec!["admin-portal".into()],
            None,
        );
        Shared::new(forwarder, std::sync::Weak::new())
    }

    /// What `filter_task` does with one broadcast.
    fn broadcast_one(sh: &mut Shared, msg: ServerMsg) -> Option<ServerMsg> {
        let key = cache_key(&msg);
        let raw = msg.clone();
        let out = sh.forwarder.publish(msg);
        if let (Some(k), true) = (key, out.is_some()) {
            sh.cache.insert(k, raw);
        }
        out
    }

    fn pending(tag: &str) -> ServerMsg {
        ServerMsg::ApprovalPending {
            tag: tag.into(),
            count: 1,
            host: None,
            devices_may_answer: false,
            agent_class: None,
            repo: None,
            repo_owner: None,
        }
    }

    #[test]
    fn a_focus_that_became_sensitive_while_the_uplink_was_down_is_not_replayed() {
        let tags = SensitiveTags::default();
        let mut sh = shared_for(Egress::Work, &tags);
        sh.forwarder
            .refresh_registry(&[focus("cody-x", "/code/blog")]);
        assert!(broadcast_one(&mut sh, pending("cody-x")).is_some());
        assert_eq!(sh.cache.len(), 1);
        assert_eq!(sh.replay().len(), 1, "still shareable: replayed");
        tags.mark_tag("cody-x");
        let replayed = sh.replay();
        assert!(
            replayed.is_empty(),
            "a now-sensitive focus must not replay: {replayed:?}"
        );
        assert!(sh.cache.is_empty(), "and is forgotten");
    }

    #[test]
    fn a_focus_that_became_phi_while_the_uplink_was_down_is_not_replayed() {
        let tags = SensitiveTags::default();
        let mut sh = shared_for(Egress::Personal, &tags);
        sh.forwarder
            .refresh_registry(&[focus("cody-a", "/code/blog")]);
        // A registry frame (stale by replay time) and a count are retained.
        let reg = ServerMsg::FocusRegistryUpdated {
            focuses: vec![focus("cody-a", "/code/blog")],
            host: None,
        };
        assert!(broadcast_one(&mut sh, reg).is_some());
        assert!(broadcast_one(&mut sh, pending("cody-a")).is_some());
        assert_eq!(sh.cache.len(), 2);
        // The registry now says cody-a is in a PHI repo.
        sh.forwarder
            .refresh_registry(&[focus("cody-a", "/code/admin-portal")]);
        let replayed = sh.replay();
        let json = serde_json::to_string(&replayed).unwrap();
        assert!(!json.contains("cody-a"), "{json}");
        assert!(
            sh.forwarder.publish(pending("cody-a")).is_none(),
            "replaying the stale registry frame did not undo what is known"
        );
    }

    #[test]
    fn a_retained_frame_for_a_tag_the_registry_dropped_is_evicted() {
        let tags = SensitiveTags::default();
        let mut sh = shared_for(Egress::Personal, &tags);
        sh.forwarder
            .refresh_registry(&[focus("cody-b", "/code/blog")]);
        assert!(broadcast_one(&mut sh, pending("cody-b")).is_some());
        sh.forwarder.refresh_registry(&[]);
        // Evicted as the registry changes, not only when a reconnect replays.
        sh.evict_dead_tags();
        assert!(sh.cache.is_empty());
        assert!(sh.replay().is_empty());
    }

    const TEST_SLACK: Duration = Duration::from_secs(120);

    /// A wall clock that follows tokio's (paused) time, plus `jump` seconds: a
    /// test moves it by storing into `jump`, as a sleeping machine's does.
    fn paused_live(jump: &Arc<AtomicU64>) -> Arc<Liveness> {
        let base = SystemTime::now();
        let t0 = tokio::time::Instant::now();
        let jump = Arc::clone(jump);
        let clock = Clock(Arc::new(move || {
            base + t0.elapsed() + Duration::from_secs(jump.load(Ordering::SeqCst))
        }));
        Liveness::new(clock, TEST_SLACK)
    }

    #[tokio::test(start_paused = true)]
    async fn the_reconnect_loop_backs_off_after_sessions_that_close_straight_after_welcome() {
        let starts = Arc::new(Mutex::new(Vec::<tokio::time::Instant>::new()));
        let seen = Arc::clone(&starts);
        let live = paused_live(&Arc::new(AtomicU64::new(0)));
        let task = tokio::spawn(async move {
            reconnect_loop(
                move || {
                    seen.lock().unwrap().push(tokio::time::Instant::now());
                    async {
                        SessionEnd::Ended {
                            up_for: Duration::ZERO,
                        }
                    }
                },
                &live,
                TEST_SLACK,
            )
            .await
        });
        tokio::time::sleep(Duration::from_secs(20)).await;
        task.abort();
        let starts = starts.lock().unwrap();
        // Waits of 1, 2, 4, 8 s: attempts at 0, 1, 3, 7 and 15 s.
        assert_eq!(starts.len(), 5, "{starts:?}");
        let gaps: Vec<u64> = starts.windows(2).map(|w| (w[1] - w[0]).as_secs()).collect();
        assert_eq!(gaps, [1, 2, 4, 8]);
    }

    #[tokio::test(start_paused = true)]
    async fn the_reconnect_loop_resets_only_after_a_session_that_stayed_up() {
        let starts = Arc::new(Mutex::new(Vec::<tokio::time::Instant>::new()));
        let seen = Arc::clone(&starts);
        let script = Arc::new(Mutex::new(VecDeque::from(vec![
            SessionEnd::Failed("x".into()),
            SessionEnd::Failed("x".into()),
            SessionEnd::Ended {
                up_for: STABLE_AFTER,
            },
            SessionEnd::Ended {
                up_for: Duration::ZERO,
            },
            SessionEnd::Ended {
                up_for: Duration::ZERO,
            },
        ])));
        let live = paused_live(&Arc::new(AtomicU64::new(0)));
        let task = tokio::spawn(async move {
            reconnect_loop(
                move || {
                    seen.lock().unwrap().push(tokio::time::Instant::now());
                    let next = script.lock().unwrap().pop_front();
                    async move { next.unwrap_or(SessionEnd::NoUplink) }
                },
                &live,
                TEST_SLACK,
            )
            .await
        });
        tokio::time::sleep(Duration::from_secs(10)).await;
        task.abort();
        let starts = starts.lock().unwrap();
        let gaps: Vec<u64> = starts.windows(2).map(|w| (w[1] - w[0]).as_secs()).collect();
        // 1 and 2 (failures), then 1 (reset by the long session), 1, 2.
        assert_eq!(gaps, [1, 2, 1, 1, 2]);
    }

    // ── the redial after a sleep: watchdog, wall clock, bounded writes ────────

    /// Everything `tracing` logs on this thread while the guard lives (a
    /// `current_thread` test runtime runs its spawned tasks on the test's thread).
    #[derive(Clone, Default)]
    struct LogBuf(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for LogBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuf {
        type Writer = LogBuf;

        fn make_writer(&'a self) -> LogBuf {
            self.clone()
        }
    }

    impl LogBuf {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
    }

    fn capture_logs() -> (LogBuf, tracing::subscriber::DefaultGuard) {
        // A scoped capture alone can miss lines: another test's thread may reach
        // a callsite first and cache "nobody is interested" (see `test_log`).
        crate::test_log::install_global_capture();
        let buf = LogBuf::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .without_time()
            .with_writer(buf.clone())
            .finish();
        (buf, tracing::subscriber::set_default(subscriber))
    }

    const WATCHDOG_TICK: Duration = Duration::from_secs(15);

    /// A reconnect loop whose first attempt `first` decides what it does and
    /// whose later ones end at once with `NoUplink` (a ten minute wait), and how
    /// many attempts it has made.
    fn loop_with_first_attempt<Fut>(
        live: &Arc<Liveness>,
        first: impl FnOnce(Arc<Liveness>) -> Fut + Send + 'static,
    ) -> (
        Arc<std::sync::atomic::AtomicUsize>,
        tokio::task::JoinHandle<()>,
    )
    where
        Fut: std::future::Future<Output = SessionEnd> + Send + 'static,
    {
        use std::sync::atomic::AtomicUsize;
        let attempts = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&attempts);
        let for_attempt = Arc::clone(live);
        let for_loop = Arc::clone(live);
        let mut first = Some(first);
        let task = tokio::spawn(async move {
            reconnect_loop(
                move || {
                    seen.fetch_add(1, Ordering::SeqCst);
                    let first = first.take();
                    let live = Arc::clone(&for_attempt);
                    async move {
                        match first {
                            Some(f) => f(live).await,
                            None => SessionEnd::NoUplink,
                        }
                    }
                },
                &for_loop,
                TEST_SLACK,
            )
            .await
        });
        (attempts, task)
    }

    #[tokio::test(start_paused = true)]
    async fn the_watchdog_forces_a_redial_when_an_attempt_never_finishes() {
        let (logs, _guard) = capture_logs();
        let live = paused_live(&Arc::new(AtomicU64::new(0)));
        // An attempt parked in an await nothing will ever wake.
        let (attempts, task) =
            loop_with_first_attempt(&live, |_| std::future::pending::<SessionEnd>());
        let dog = tokio::spawn(watchdog(Arc::clone(&live), WATCHDOG_TICK, TEST_SLACK));

        // Not yet overdue: the loop said it would be done within TEST_SLACK.
        tokio::time::sleep(TEST_SLACK - Duration::from_secs(5)).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(!logs.text().contains("stalled"), "{}", logs.text());

        // Overdue at the first watchdog tick past it: a fresh dial.
        tokio::time::sleep(Duration::from_secs(5) + WATCHDOG_TICK * 2).await;
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            2,
            "the watchdog did not make the loop dial again"
        );
        let text = logs.text();
        let stalled: Vec<&str> = text
            .lines()
            .filter(|l| l.contains("uplink stalled for"))
            .collect();
        assert_eq!(stalled.len(), 1, "{text}");
        assert!(stalled[0].contains("WARN"), "{}", stalled[0]);
        assert!(
            stalled[0].contains("uplink stalled for 135s; forcing a redial"),
            "{}",
            stalled[0]
        );
        task.abort();
        dog.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn the_watchdog_leaves_a_connected_session_alone_however_long_it_lasts() {
        let (logs, _guard) = capture_logs();
        let live = paused_live(&Arc::new(AtomicU64::new(0)));
        let (attempts, task) = loop_with_first_attempt(&live, |live| async move {
            live.set_connected(true);
            std::future::pending::<SessionEnd>().await
        });
        let dog = tokio::spawn(watchdog(Arc::clone(&live), WATCHDOG_TICK, TEST_SLACK));

        tokio::time::sleep(Duration::from_secs(3600)).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(!logs.text().contains("stalled"), "{}", logs.text());
        task.abort();
        dog.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_wall_clock_jump_during_the_backoff_does_not_postpone_the_retry() {
        let jump = Arc::new(AtomicU64::new(0));
        let live = paused_live(&jump);
        let starts = Arc::new(Mutex::new(Vec::<tokio::time::Instant>::new()));
        let seen = Arc::clone(&starts);
        let looping = Arc::clone(&live);
        // Every attempt ends `NoUplink`: a ten minute wait, by the clock.
        let task = tokio::spawn(async move {
            reconnect_loop(
                move || {
                    seen.lock().unwrap().push(tokio::time::Instant::now());
                    async { SessionEnd::NoUplink }
                },
                &looping,
                TEST_SLACK,
            )
            .await
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(starts.lock().unwrap().len(), 1, "waiting");

        // The machine sleeps for ten minutes: the wall clock moves, tokio's
        // monotonic clock does not.
        jump.store(NO_UPLINK_RETRY.as_secs(), Ordering::SeqCst);
        tokio::time::sleep(WALL_POLL + Duration::from_secs(1)).await;
        let starts = starts.lock().unwrap();
        assert_eq!(
            starts.len(),
            2,
            "ten minutes of sleep passed on the wall clock and the retry was still waiting"
        );
        assert!(
            starts[1] - starts[0] < Duration::from_secs(30),
            "{starts:?}"
        );
        task.abort();
    }

    /// The Mac's own kernel buffers hold only so much: with the peer's receive
    /// buffer shrunk, a few MB written to a peer that reads nothing do not fit.
    async fn wedged_ws() -> (Ws, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let size: libc::c_int = 1;
        // SAFETY: a plain setsockopt on a descriptor the listener keeps open,
        // with a pointer to a live c_int of the size passed.
        unsafe {
            libc::setsockopt(
                std::os::fd::AsRawFd::as_raw_fd(&listener),
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                std::ptr::addr_of!(size).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
        let port = listener.local_addr().unwrap().port();
        // Upgrades, then reads nothing and closes nothing for as long as it lives.
        let peer = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let _ws = tokio_tungstenite::accept_async(sock).await.unwrap();
            std::future::pending::<()>().await;
        });
        let (ws, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}"))
            .await
            .unwrap();
        (ws, peer)
    }

    fn a_frame_no_socket_buffer_holds() -> UplinkFrame {
        UplinkFrame::Reply {
            id: "x".repeat(32 * 1024 * 1024),
            msg: ServerMsg::Pong,
        }
    }

    #[tokio::test]
    async fn a_write_to_a_peer_that_reads_nothing_fails_at_its_deadline_instead_of_blocking() {
        let (mut ws, _peer) = wedged_ws().await;
        let sent = tokio::time::timeout(
            Duration::from_secs(10),
            send_frame(
                &mut ws,
                &a_frame_no_socket_buffer_holds(),
                Duration::from_millis(200),
            ),
        )
        .await
        .expect("send_frame is still blocked on a peer that reads nothing, 10 s on");
        assert!(sent.is_err(), "the write cannot have completed: {sent:?}");
    }

    #[tokio::test]
    async fn dropping_a_stream_whose_peer_answers_nothing_takes_no_longer_than_its_deadline() {
        let (mut ws, _peer) = wedged_ws().await;
        // The big frame is left half written: the close frame cannot follow it.
        // (Not `send_frame`: this test is about `close_bounded` alone.)
        let big = serde_json::to_string(&a_frame_no_socket_buffer_holds()).unwrap();
        let _ = tokio::time::timeout(Duration::from_millis(100), ws.send(Message::Text(big))).await;
        tokio::time::timeout(
            Duration::from_secs(10),
            close_bounded(ws, Duration::from_millis(200)),
        )
        .await
        .expect("close_bounded is still waiting for a peer that answers nothing, 10 s on");
    }

    // ── the watchdog's restart reaches a loop that is waiting ─────────────────

    #[tokio::test(start_paused = true)]
    async fn a_watchdog_restart_during_the_wait_between_attempts_dials_at_once() {
        let live = paused_live(&Arc::new(AtomicU64::new(0)));
        let starts = Arc::new(Mutex::new(Vec::<tokio::time::Instant>::new()));
        let seen = Arc::clone(&starts);
        let looping = Arc::clone(&live);
        // Every attempt ends `NoUplink`: a ten minute wait.
        let task = tokio::spawn(async move {
            reconnect_loop(
                move || {
                    seen.lock().unwrap().push(tokio::time::Instant::now());
                    async { SessionEnd::NoUplink }
                },
                &looping,
                TEST_SLACK,
            )
            .await
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(starts.lock().unwrap().len(), 1, "in its ten minute wait");

        live.restart.notify_one();
        tokio::time::sleep(Duration::from_secs(2)).await;
        let starts = starts.lock().unwrap();
        assert_eq!(
            starts.len(),
            2,
            "the watchdog said to redial and the loop sat out its wait"
        );
        assert!(
            starts[1] - starts[0] < Duration::from_secs(10),
            "{starts:?}"
        );
        task.abort();
    }

    // ── how long the primary has been silent ──────────────────────────────────

    #[tokio::test(start_paused = true)]
    async fn a_sleep_is_silence_though_the_monotonic_clock_hardly_moved() {
        let jump = Arc::new(AtomicU64::new(0));
        let live = paused_live(&jump);
        let idle = Duration::from_secs(75);
        let heard_at = tokio::time::Instant::now();
        let heard_wall = live.clock.now();
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(
            silent_for(&live.clock, heard_at, heard_wall) < idle,
            "a second of silence is not idle"
        );

        // The machine sleeps for two minutes: the wall clock runs, tokio's
        // monotonic clock (which stops with the machine) does not.
        jump.store(120, Ordering::SeqCst);
        let silent = silent_for(&live.clock, heard_at, heard_wall);
        assert!(
            silent >= idle,
            "two minutes of sleep counted as only {silent:?} of silence"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn silence_counts_on_the_monotonic_clock_when_the_wall_clock_stands_still() {
        let frozen = SystemTime::now();
        let clock = Clock(Arc::new(move || frozen));
        let heard_at = tokio::time::Instant::now();
        let heard_wall = clock.now();
        tokio::time::advance(Duration::from_secs(80)).await;
        let silent = silent_for(&clock, heard_at, heard_wall);
        assert!(
            silent >= Duration::from_secs(80),
            "80 s of monotonic silence counted as only {silent:?}"
        );
    }

    // ── the watchdog and a machine that slept ─────────────────────────────────

    #[tokio::test(start_paused = true)]
    async fn a_clock_jump_while_disconnected_is_logged_as_a_jump_not_a_stall_and_redials() {
        let (logs, _guard) = capture_logs();
        let jump = Arc::new(AtomicU64::new(0));
        let live = paused_live(&jump);
        let (attempts, task) =
            loop_with_first_attempt(&live, |_| std::future::pending::<SessionEnd>());
        let dog = tokio::spawn(watchdog(Arc::clone(&live), WATCHDOG_TICK, TEST_SLACK));

        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);

        // The machine sleeps for 100 s, well inside the loop's own deadline.
        jump.store(100, Ordering::SeqCst);
        tokio::time::sleep(WATCHDOG_TICK).await;
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            2,
            "the machine woke up and the loop was not told to dial again"
        );
        let text = logs.text();
        let jumped: Vec<&str> = text
            .lines()
            .filter(|l| l.contains("system clock jumped"))
            .collect();
        assert_eq!(jumped.len(), 1, "{text}");
        assert!(
            jumped[0].contains("INFO"),
            "a jump is not a fault: {}",
            jumped[0]
        );
        assert!(
            jumped[0].contains("uplink: system clock jumped 100s (sleep?); redialling"),
            "{}",
            jumped[0]
        );
        assert!(
            !text.contains("stalled"),
            "a sleep is not a stall, and must not be reported as one: {text}"
        );

        // Nothing more is said about it later.
        tokio::time::sleep(Duration::from_secs(60)).await;
        let text = logs.text();
        assert!(!text.contains("stalled"), "{text}");
        assert_eq!(
            text.lines()
                .filter(|l| l.contains("system clock jumped"))
                .count(),
            1,
            "{text}"
        );
        task.abort();
        dog.abort();
    }

    // ── a panic in the loop does not end the uplink ───────────────────────────

    #[tokio::test(start_paused = true)]
    async fn a_panic_in_the_uplink_loop_is_logged_and_the_loop_runs_again_after_a_growing_wait() {
        let (logs, _guard) = capture_logs();
        let live = paused_live(&Arc::new(AtomicU64::new(0)));
        let starts = Arc::new(Mutex::new(Vec::<tokio::time::Instant>::new()));
        let seen = Arc::clone(&starts);
        tokio::time::timeout(
            Duration::from_secs(600),
            supervised(
                || {
                    let call = {
                        let mut s = seen.lock().unwrap();
                        s.push(tokio::time::Instant::now());
                        s.len()
                    };
                    async move {
                        match call {
                            1 => panic!("boom one"),
                            2 => panic!("boom {call}"),
                            _ => {}
                        }
                    }
                },
                &live,
                TEST_SLACK,
            ),
        )
        .await
        .expect("supervision did not end when the loop finally returned");

        let starts = starts.lock().unwrap();
        assert_eq!(starts.len(), 3, "{starts:?}");
        let gaps: Vec<u64> = starts.windows(2).map(|w| (w[1] - w[0]).as_secs()).collect();
        assert_eq!(gaps, [1, 2], "the wait after a panic doubles");

        let text = logs.text();
        let panics: Vec<&str> = text
            .lines()
            .filter(|l| l.contains("uplink task panicked"))
            .collect();
        assert_eq!(panics.len(), 2, "{text}");
        assert!(panics[0].contains("ERROR"), "{}", panics[0]);
        assert!(panics[0].contains("boom one"), "{}", panics[0]);
        assert!(panics[0].contains("restarting in 1s"), "{}", panics[0]);
        assert!(panics[1].contains("ERROR"), "{}", panics[1]);
        assert!(panics[1].contains("boom 2"), "{}", panics[1]);
        assert!(panics[1].contains("restarting in 2s"), "{}", panics[1]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_panic_after_a_long_healthy_run_starts_the_wait_over() {
        let live = paused_live(&Arc::new(AtomicU64::new(0)));
        let starts = Arc::new(Mutex::new(Vec::<tokio::time::Instant>::new()));
        let seen = Arc::clone(&starts);
        tokio::time::timeout(
            Duration::from_secs(600),
            supervised(
                || {
                    let call = {
                        let mut s = seen.lock().unwrap();
                        s.push(tokio::time::Instant::now());
                        s.len()
                    };
                    async move {
                        match call {
                            1 | 2 => panic!("early"),
                            3 => {
                                tokio::time::sleep(STABLE_AFTER).await;
                                panic!("late")
                            }
                            _ => {}
                        }
                    }
                },
                &live,
                TEST_SLACK,
            ),
        )
        .await
        .expect("supervision did not end when the loop finally returned");

        let starts = starts.lock().unwrap();
        let gaps: Vec<u64> = starts.windows(2).map(|w| (w[1] - w[0]).as_secs()).collect();
        // Waits of 1 and 2 s after the quick panics; then the third run lasted
        // 30 s, so its panic waits 1 s again (not 4).
        assert_eq!(gaps, [1, 2, 31]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_loop_that_returns_ends_supervision_without_a_restart_or_an_error() {
        let (logs, _guard) = capture_logs();
        let live = paused_live(&Arc::new(AtomicU64::new(0)));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
        tokio::time::timeout(
            Duration::from_secs(600),
            supervised(
                || {
                    seen.fetch_add(1, Ordering::SeqCst);
                    async {}
                },
                &live,
                TEST_SLACK,
            ),
        )
        .await
        .expect("supervision did not end when the loop returned");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(!logs.text().contains("panicked"), "{}", logs.text());
    }

    #[tokio::test(start_paused = true)]
    async fn a_panic_that_took_a_connected_session_with_it_does_not_hold_the_watchdog_off() {
        let (logs, _guard) = capture_logs();
        let live = paused_live(&Arc::new(AtomicU64::new(0)));
        let for_loop = Arc::clone(&live);
        let task = tokio::spawn(async move {
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let live_in_loop = Arc::clone(&for_loop);
            supervised(
                || {
                    let call = calls.fetch_add(1, Ordering::SeqCst);
                    let live = Arc::clone(&live_in_loop);
                    async move {
                        if call == 0 {
                            // Admitted, and then the loop panics.
                            live.set_connected(true);
                            panic!("boom while connected");
                        }
                        // The restarted loop is stuck in an await nothing wakes.
                        std::future::pending::<()>().await;
                    }
                },
                &for_loop,
                TEST_SLACK,
            )
            .await
        });
        let dog = tokio::spawn(watchdog(Arc::clone(&live), WATCHDOG_TICK, TEST_SLACK));

        // The restarted loop said it would make progress within TEST_SLACK and
        // did not: with no session up, the watchdog must say so.
        tokio::time::sleep(TEST_SLACK + WATCHDOG_TICK * 4).await;
        let text = logs.text();
        assert!(text.contains("boom while connected"), "{text}");
        assert!(
            text.contains("uplink stalled for"),
            "the session died with the panic, yet the watchdog still counted it as connected: {text}"
        );
        task.abort();
        dog.abort();
    }

    // ── what a session holds is released however it ends ──────────────────────

    /// A session as `run_session` has it once admitted: the relay's uplink is
    /// this session's queue and the watchdog has been told it is connected.
    fn admitted<'a>(
        env: &'a Env,
        shared: &'a Arc<Mutex<Shared>>,
        live: &'a Liveness,
        queue: &mpsc::Sender<UplinkFrame>,
    ) -> Admitted<'a> {
        env.relay.set_up(Some(queue.clone()));
        live.set_connected(true);
        Admitted {
            env,
            shared,
            live,
            routed: RoutedReads::default(),
            act_tx: None,
        }
    }

    #[tokio::test]
    async fn the_routed_reads_and_attaches_of_a_session_that_ended_are_closed_with_it() {
        let rig = RoutedRig::new();
        rig.set_registry(vec![focus("cody-b", "/code/blog")]);
        let live = Liveness::new(Clock::system(), TEST_SLACK);
        let mut session = admitted(&rig.env, &rig.shared, &live, &rig.out);
        handle_request(
            &rig.env,
            &rig.shared,
            &mut session.routed,
            &rig.out,
            true,
            "read-1".into(),
            ClientMsg::SessionList { host: None },
        );
        handle_request(
            &rig.env,
            &rig.shared,
            &mut session.routed,
            &rig.out,
            true,
            "attach-1".into(),
            ClientMsg::SessionAttach {
                tag: "cody-b".into(),
                host: None,
                approval_cards: false,
            },
        );
        assert!(rig.opened("read-1"), "set-up: the read is open");
        assert!(rig.opened("attach-1"), "set-up: the attach is open");

        drop(session);
        assert!(
            !rig.opened("read-1"),
            "the session ended and its routed read is still open"
        );
        assert!(
            !rig.opened("attach-1"),
            "the session ended and its routed attach is still open"
        );
    }

    #[tokio::test]
    async fn a_verb_waiting_on_the_primary_when_the_session_ends_is_answered_server_unreachable() {
        let mut rig = RoutedRig::new();
        let live = Liveness::new(Clock::system(), TEST_SLACK);
        let session = admitted(&rig.env, &rig.shared, &live, &rig.out);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let revoke = |id: &str| ClientMsg::DeviceRevoke {
            request_id: id.into(),
            device: "a-phone".into(),
        };
        rig.env.relay.relay_verb(revoke("mine"), "conn-1", &tx);
        assert!(
            matches!(rig.out_rx.try_recv(), Ok(UplinkFrame::Client { .. })),
            "set-up: the verb went up to the primary"
        );
        assert!(rx.try_recv().is_err(), "set-up: nobody has answered it");

        drop(session);
        match rx.try_recv() {
            Ok(ServerMsg::DeviceAdminError { request_id, reason }) => {
                assert_eq!(
                    (request_id.as_str(), reason.as_str()),
                    ("mine", SERVER_UNREACHABLE)
                )
            }
            other => panic!("the waiting verb was left unanswered: {other:?}"),
        }

        // And a verb sent after the session ended is refused, not queued for
        // a primary that is gone.
        rig.env.relay.relay_verb(revoke("later"), "conn-1", &tx);
        match rx.try_recv() {
            Ok(ServerMsg::DeviceAdminError { request_id, reason }) => {
                assert_eq!(
                    (request_id.as_str(), reason.as_str()),
                    ("later", SERVER_UNREACHABLE)
                )
            }
            other => panic!("a verb after the session ended was not refused: {other:?}"),
        }
        assert!(rig.out_rx.try_recv().is_err(), "nothing more went up");
    }

    #[tokio::test(start_paused = true)]
    async fn after_a_session_ends_the_watchdog_may_force_the_next_dial() {
        let (logs, _guard) = capture_logs();
        let rig = RoutedRig::new();
        let live = paused_live(&Arc::new(AtomicU64::new(0)));
        drop(admitted(&rig.env, &rig.shared, &live, &rig.out));

        // The loop's next attempt is stuck in an await nothing wakes.
        let (attempts, task) =
            loop_with_first_attempt(&live, |_| std::future::pending::<SessionEnd>());
        let dog = tokio::spawn(watchdog(Arc::clone(&live), WATCHDOG_TICK, TEST_SLACK));
        tokio::time::sleep(TEST_SLACK + WATCHDOG_TICK * 4).await;
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            2,
            "the ended session still counted as connected, so the watchdog stood down"
        );
        assert!(
            logs.text().contains("uplink stalled for"),
            "{}",
            logs.text()
        );
        task.abort();
        dog.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_dropped_mid_flight_by_the_watchdog_releases_everything_it_held() {
        let (logs, _guard) = capture_logs();
        let mut rig = RoutedRig::new();
        let live = paused_live(&Arc::new(AtomicU64::new(0)));
        // The verb is sent while the session lives, from the test's side.
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut out_rx = std::mem::replace(&mut rig.out_rx, mpsc::channel(1).1);
        let rig = Arc::new(rig);
        let session_task = tokio::spawn({
            let rig = Arc::clone(&rig);
            let live = Arc::clone(&live);
            async move {
                let mut session = admitted(&rig.env, &rig.shared, &live, &rig.out);
                handle_request(
                    &rig.env,
                    &rig.shared,
                    &mut session.routed,
                    &rig.out,
                    true,
                    "read-1".into(),
                    ClientMsg::SessionList { host: None },
                );
                std::future::pending::<()>().await;
            }
        });
        for _ in 0..100 {
            if rig.opened("read-1") {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(rig.opened("read-1"), "set-up: the session opened a read");
        rig.env.relay.relay_verb(
            ClientMsg::DeviceRevoke {
                request_id: "mine".into(),
                device: "a-phone".into(),
            },
            "conn-1",
            &tx,
        );
        let mut went_up = false;
        // (The read's own reply is in the queue too.)
        while let Ok(frame) = out_rx.try_recv() {
            went_up |= matches!(frame, UplinkFrame::Client { .. });
        }
        assert!(went_up, "set-up: the verb went up");

        // What the watchdog does to an attempt: drops its future mid-flight.
        session_task.abort();
        assert!(session_task.await.unwrap_err().is_cancelled());

        assert!(
            !rig.opened("read-1"),
            "the session was dropped and its routed read is still open"
        );
        match rx.try_recv() {
            Ok(ServerMsg::DeviceAdminError { request_id, reason }) => {
                assert_eq!(
                    (request_id.as_str(), reason.as_str()),
                    ("mine", SERVER_UNREACHABLE)
                )
            }
            other => panic!("the waiting verb was left unanswered: {other:?}"),
        }

        // And the watchdog is free to act on the loop that comes next.
        let (attempts, task) =
            loop_with_first_attempt(&live, |_| std::future::pending::<SessionEnd>());
        let dog = tokio::spawn(watchdog(Arc::clone(&live), WATCHDOG_TICK, TEST_SLACK));
        tokio::time::sleep(TEST_SLACK + WATCHDOG_TICK * 4).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 2, "{}", logs.text());
        task.abort();
        dog.abort();
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_tag_key_that_is_not_mode_0600_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tag-key");
        std::fs::write(&path, [9u8; 32]).unwrap();
        set_mode(&path, 0o644);
        let err = load_or_create_tag_key(&path).expect_err("a world-readable key is refused");
        assert!(err.to_string().contains("tag-key"), "{err}");
        set_mode(&path, 0o600);
        assert_eq!(load_or_create_tag_key(&path).unwrap(), [9u8; 32]);
    }

    #[test]
    fn an_empty_or_short_tag_key_is_refused_and_left_alone_never_regenerated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tag-key");
        for content in [&b""[..], &b"short"[..]] {
            std::fs::write(&path, content).unwrap();
            #[cfg(unix)]
            set_mode(&path, 0o600);
            let err = load_or_create_tag_key(&path).expect_err("not a key");
            assert!(err.to_string().contains("tag-key"), "{err}");
            assert_eq!(std::fs::read(&path).unwrap(), content);
        }
    }

    #[test]
    fn creating_the_tag_key_leaves_no_temporary_file_behind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tag-key");
        load_or_create_tag_key(&path).unwrap();
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, ["tag-key"]);
        assert_eq!(std::fs::read(&path).unwrap().len(), 32);
    }

    #[cfg(unix)]
    #[test]
    fn a_token_file_that_is_not_mode_0600_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("uplink-token");
        std::fs::write(&path, "tok\n").unwrap();
        set_mode(&path, 0o644);
        let err = read_token(&path).expect_err("a world-readable token is refused");
        assert!(err.contains("uplink-token"), "{err}");
        set_mode(&path, 0o600);
        assert_eq!(read_token(&path).unwrap(), "tok");
    }

    #[test]
    fn a_job_is_phi_by_its_plan_path_pr_url_or_origin_not_only_its_repo() {
        let mut f = forwarder(Egress::Personal);
        f.refresh_registry(&[
            focus("cody-a", "/code/admin-portal"),
            focus("cody-b", "/code/blog"),
        ]);
        let with = |id: &str, extra: serde_json::Value| {
            let mut j = job(id, "/code/blog");
            j["plan_path"] = "/code/blog/plan.md".into();
            for (k, v) in extra.as_object().unwrap() {
                j[k] = v.clone();
            }
            j
        };
        let out = f
            .publish(jobs_msg(vec![
                with(
                    "plan0000",
                    serde_json::json!({"plan_path": "/code/admin-portal-feat/plan.md"}),
                ),
                with(
                    "pr000000",
                    serde_json::json!({"pr_url": "https://github.com/o/referral-monitor/pull/3"}),
                ),
                with(
                    "orig-phi0",
                    serde_json::json!({"origin": {"focus": "cody-a"}}),
                ),
                with(
                    "orig-unk0",
                    serde_json::json!({"origin": {"focus": "ghost"}}),
                ),
                with(
                    "orig-name",
                    serde_json::json!({"origin": {"focus_name": "admin-portal"}}),
                ),
                with(
                    "okok0000",
                    serde_json::json!({"origin": {"focus": "cody-b"}}),
                ),
            ]))
            .unwrap();
        match out {
            ServerMsg::MotherJobs { jobs, .. } => assert_eq!(
                jobs.iter().map(|j| j.id.as_str()).collect::<Vec<_>>(),
                ["okok0000"]
            ),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_worktree_whose_git_file_points_into_a_phi_repo_is_phi() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path().join("scratch-checkout");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(
            wt.join(".git"),
            "gitdir: /code/admin-portal/.git/worktrees/scratch-checkout\n",
        )
        .unwrap();
        let mut f = forwarder(Egress::Personal);
        f.refresh_registry(&[focus("cody-w", wt.to_str().unwrap())]);
        assert!(f.publish(pending("cody-w")).is_none());
        // The same shape pointing elsewhere is not PHI.
        std::fs::write(wt.join(".git"), "gitdir: /code/blog/.git/worktrees/x\n").unwrap();
        f.refresh_registry(&[focus("cody-w", wt.to_str().unwrap())]);
        assert!(f.publish(pending("cody-w")).is_some());
    }

    #[test]
    fn a_cancel_request_is_forgotten_once_its_pairing_has_ended() {
        let (relay, mut up, tx, _rx) = relay_pair(SatelliteAdmin::Full);
        level(&relay, SatelliteAdmin::Full);
        relay.relay_verb(
            ClientMsg::DevicePairCancel {
                request_id: "c".into(),
                pairing_id: "p9".into(),
                origin: None,
            },
            "conn-1",
            &tx,
        );
        assert!(up.try_recv().is_ok());
        assert_eq!(relay.state.lock().unwrap().requests.len(), 1);
        relay.from_primary(ServerMsg::DevicePairOutcome {
            pairing_id: "p9".into(),
            outcome: crate::ipc::devices::PairOutcomeKind::Cancelled,
            name: None,
            kind: None,
            replaced: false,
        });
        assert!(relay.state.lock().unwrap().requests.is_empty());
    }

    fn a_card_frame(safe: bool) -> ServerMsg {
        use crate::approvals::display::ApprovalDisplay;
        use crate::approvals::request::ToolKind;
        let input = serde_json::json!({ "command": "ls" });
        let kind = ToolKind::of("Bash");
        let wire: crate::approvals::wire::ApprovalRequestWire =
            serde_json::from_value(serde_json::json!({
                "request_id": "req-1",
                "tag": "t",
                "tool_use_id": "tu-1",
                "agent": { "name": "Cody" },
                "tool_name": "Bash",
                "display_name": "Bash",
                "tool_kind": kind,
                "input": input,
                "display": ApprovalDisplay::build(kind, &input),
                "cwd": "/Users/x/repo",
                "reason": { "kind": "ask_rule", "text": "r" },
                "flags": {
                    "default_to_no": false,
                    "suppress_always_allow_rule": false,
                    "requires_user_interaction": false,
                    "classifier_approvable": false
                },
                "options": ["allow_once", "deny", "deny_and_stop", "deny_with_note"],
                "created_at_ms": 1_733_400_000_000u64,
                "deadline_at_ms": 1_733_400_900_000u64
            }))
            .unwrap();
        let mut card =
            crate::approvals::device::card_for(crate::ipc::devices::DeviceKind::Iphone, &wire);
        if !safe {
            card.card_digest = "not the digest of this card".into();
        }
        assert_eq!(crate::approvals::device::card_safe(&card), safe);
        ServerMsg::SessionApprovalCard {
            tag: "t".into(),
            host: None,
            card,
        }
    }

    #[test]
    fn a_card_counts_as_offered_only_while_its_attach_holds_it_with_the_gate_open() {
        let relay = UplinkRelay::new(SatelliteAdmin::Full);
        let since = |card: &str| relay.card_offered_since("t", "dev", card);
        assert_eq!(since("c1"), None, "never offered");
        relay.note_card_offered("t", "dev", 1, "c1");
        assert!(since("c1").is_some());
        assert_eq!(since("c2"), None, "another card was not offered");
        // The preview counts of an offered card change: still the same offer.
        relay.note_card_offered("t", "dev", 1, "c1");
        assert!(since("c1").is_some());
        // The gate is seen closed: nothing offered counts, and a card that
        // returns must be offered again.
        relay.withdraw_offers("t", "dev");
        assert_eq!(since("c1"), None);
        // Another device's offers are its own.
        relay.note_card_offered("t", "other", 2, "c1");
        assert_eq!(since("c1"), None);
        assert!(relay.card_offered_since("t", "other", "c1").is_some());
    }

    #[test]
    fn each_attach_keeps_its_own_record_and_any_live_attach_holding_the_card_counts() {
        let relay = UplinkRelay::new(SatelliteAdmin::Full);
        relay.note_card_offered("t", "dev", 1, "c1");
        // A second attach looking never disturbs the first one's record.
        relay.note_gate_open("t", "dev", 2);
        assert!(relay.attach_holds("t", "dev", 1, "c1"));
        assert!(!relay.attach_holds("t", "dev", 2, "c1"));
        assert!(relay.card_offered_since("t", "dev", "c1").is_some());
        // The second attach ending removes only its own record.
        relay.attach_ended("t", "dev", 2);
        assert!(relay.card_offered_since("t", "dev", "c1").is_some());
        // And the first one ending removes the last.
        relay.attach_ended("t", "dev", 1);
        assert_eq!(relay.card_offered_since("t", "dev", "c1"), None);
        // Cards that left an attach stop counting.
        relay.note_card_offered("t", "dev", 3, "c1");
        relay.note_cards_present("t", "dev", 3, &std::collections::HashSet::new());
        assert_eq!(relay.card_offered_since("t", "dev", "c1"), None);
    }

    #[test]
    fn the_earliest_open_among_the_attaches_holding_the_card_is_used() {
        let relay = UplinkRelay::new(SatelliteAdmin::Full);
        relay.note_gate_open_at("t", "dev", 1, 1_000);
        relay.note_gate_open_at("t", "dev", 2, 5_000);
        for a in [1, 2] {
            relay.note_card_offered("t", "dev", a, "c1");
        }
        assert_eq!(relay.card_offered_since("t", "dev", "c1"), Some(1_000));
        // The earlier attach goes away: the device has been entitled since the
        // earliest one that still holds the card.
        relay.attach_ended("t", "dev", 1);
        assert_eq!(relay.card_offered_since("t", "dev", "c1"), Some(5_000));
        // A closure clears every attach's record, so the earliest can never
        // predate a withdrawal: the reopening starts afresh.
        relay.note_gate_open_at("t", "dev", 3, 2_000);
        relay.note_card_offered("t", "dev", 3, "c1");
        relay.withdraw_offers("t", "dev");
        relay.note_gate_open_at("t", "dev", 2, 9_000);
        relay.note_gate_open_at("t", "dev", 3, 9_500);
        relay.note_card_offered("t", "dev", 3, "c1");
        assert_eq!(relay.card_offered_since("t", "dev", "c1"), Some(9_500));
    }

    #[test]
    fn a_card_the_forwarder_withheld_for_a_reason_that_can_pass_is_looked_at_again() {
        let card = a_card_frame(true);
        assert_eq!(after(&card, Delivery::Withheld), AfterDelivery::Again);
        // A full queue is looked at again too, and a sent card is done.
        assert_eq!(after(&card, Delivery::QueueFull), AfterDelivery::Again);
        assert_eq!(after(&card, Delivery::Queued), AfterDelivery::Done);
    }

    #[test]
    fn a_card_that_fails_card_safe_is_given_up_on_not_retried_every_second() {
        let card = a_card_frame(false);
        assert_eq!(after(&card, Delivery::Withheld), AfterDelivery::GiveUp);
    }

    #[test]
    fn another_frame_the_forwarder_withheld_has_nothing_to_retry() {
        let gate = ServerMsg::SessionDeviceGate {
            tag: "t".into(),
            host: None,
            open: true,
            approvals: None,
            images: None,
        };
        assert_eq!(after(&gate, Delivery::Withheld), AfterDelivery::Done);
        assert_eq!(after(&gate, Delivery::QueueFull), AfterDelivery::Again);
    }

    #[test]
    fn a_full_uplink_queue_refuses_a_verb_instead_of_growing() {
        let relay = UplinkRelay::new(SatelliteAdmin::Full);
        let (up_tx, _up_rx) = mpsc::channel(1);
        relay.set_up(Some(up_tx));
        level(&relay, SatelliteAdmin::Full);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let list = || ClientMsg::DeviceList {
            request_id: "l".into(),
        };
        relay.relay_verb(list(), "c", &tx);
        relay.relay_verb(list(), "c", &tx);
        match rx.try_recv() {
            Ok(ServerMsg::DeviceAdminError { reason, .. }) => {
                assert_eq!(reason, SERVER_UNREACHABLE)
            }
            other => panic!("{other:?}"),
        }
    }

    // ── routed reads: how many, and which ids ─────────────────────────────────

    /// A personal satellite's uplink end over an empty in-memory daemon: what
    /// `handle_request` needs, and a way to see what it answered and opened.
    struct RoutedRig {
        env: Env,
        shared: Arc<Mutex<Shared>>,
        mgr: Arc<Mutex<crate::ipc::session_manager::SessionManager>>,
        routed: RoutedReads,
        out: mpsc::Sender<UplinkFrame>,
        out_rx: mpsc::Receiver<UplinkFrame>,
        _dir: tempfile::TempDir,
    }

    impl RoutedRig {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let mgr = Arc::new(Mutex::new(
                crate::ipc::session_manager::SessionManager::new(),
            ));
            let tags = SensitiveTags::default();
            let env = Env {
                setup: SatelliteSetup {
                    host: "kobe".into(),
                    uplink: crate::config::UplinkConfig {
                        egress: Egress::Personal,
                        ..Default::default()
                    },
                    phi_repos: vec!["admin-portal".into()],
                },
                tag_key_path: dir.path().join("tag-key"),
                tx: broadcast::channel(8).0,
                sensitive: tags.clone(),
                dispatch: LocalDispatch::for_test(Arc::clone(&mgr), dir.path().to_path_buf()),
                relay: UplinkRelay::new(SatelliteAdmin::Full),
                timings: UplinkTimings::default(),
                config_path: None,
                visuals: None,
            };
            let (out, out_rx) = mpsc::channel(OUT_QUEUE);
            Self {
                env,
                shared: Arc::new(Mutex::new(shared_for(Egress::Personal, &tags))),
                mgr,
                routed: RoutedReads::default(),
                out,
                out_rx,
                _dir: dir,
            }
        }

        /// The primary routes a `SessionList` read under `id`.
        fn request(&mut self, id: &str) {
            handle_request(
                &self.env,
                &self.shared,
                &mut self.routed,
                &self.out,
                true,
                id.to_string(),
                ClientMsg::SessionList { host: None },
            );
        }

        /// The daemon's focus registry, as `handle_request` re-reads it.
        fn set_registry(&self, focuses: Vec<crate::ipc::protocol::FocusMeta>) {
            self.mgr.lock().unwrap().set_focus_registry(focuses);
        }

        /// The primary routes a `SessionAttach` of `tag` under `id`.
        fn attach(&mut self, id: &str, tag: &str) {
            handle_request(
                &self.env,
                &self.shared,
                &mut self.routed,
                &self.out,
                true,
                id.to_string(),
                ClientMsg::SessionAttach {
                    tag: tag.to_string(),
                    host: None,
                    approval_cards: false,
                },
            );
        }

        /// The next reply must be this refusal of `tag`.
        async fn expect_refusal(&mut self, id: &str, tag: &str, want: AttachRefusal) {
            let (answered, msg) = self.next_reply().await;
            assert_eq!(answered, id);
            match msg {
                ServerMsg::SessionAttachRefused {
                    tag: t,
                    host,
                    reason,
                    ..
                } => {
                    assert_eq!(
                        (t.as_str(), host.as_deref(), reason),
                        (tag, Some("kobe"), want)
                    );
                }
                other => panic!("expected a typed refusal, got {other:?}"),
            }
        }

        /// Is a local connection standing in for the requester `id` open?
        fn opened(&self, id: &str) -> bool {
            self.mgr
                .lock()
                .unwrap()
                .client_sender_registry()
                .lock()
                .unwrap()
                .contains_key(&format!("uplink:{id}"))
        }

        /// The next frame sent upward, which must be a reply.
        async fn next_reply(&mut self) -> (String, ServerMsg) {
            let frame = tokio::time::timeout(Duration::from_secs(5), self.out_rx.recv())
                .await
                .expect("a reply was sent upward")
                .expect("the uplink queue is open");
            match frame {
                UplinkFrame::Reply { id, msg } => (id, msg),
                other => panic!("{other:?}"),
            }
        }

        /// Nothing (more) was sent upward, after the runtime had every chance.
        async fn assert_silent(&mut self) {
            for _ in 0..8 {
                tokio::task::yield_now().await;
            }
            let extra = self.out_rx.try_recv();
            assert!(extra.is_err(), "no reply was expected: {extra:?}");
        }

        /// `MAX_ROUTED` distinct reads, each answered and each still open.
        async fn fill_to_the_cap(&mut self) {
            for i in 0..MAX_ROUTED {
                self.request(&format!("r{i}"));
            }
            for _ in 0..MAX_ROUTED {
                let (id, msg) = self.next_reply().await;
                assert!(
                    matches!(msg, ServerMsg::SessionListResp { .. }),
                    "{id}: {msg:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_routed_read_beyond_the_cap_is_refused_withheld_and_opens_nothing() {
        let mut rig = RoutedRig::new();
        rig.fill_to_the_cap().await;
        rig.request("one-too-many");
        let (id, msg) = rig.next_reply().await;
        assert_eq!(id, "one-too-many");
        assert!(matches!(msg, ServerMsg::Withheld { .. }), "{msg:?}");
        assert!(!rig.opened("one-too-many"), "no read was opened");
        rig.assert_silent().await;
    }

    #[tokio::test]
    async fn a_routed_read_that_is_already_open_is_not_refused_by_the_cap() {
        let mut rig = RoutedRig::new();
        rig.fill_to_the_cap().await;
        // The primary asks again under an id this uplink already serves.
        rig.request("r0");
        let (id, msg) = rig.next_reply().await;
        assert_eq!(id, "r0");
        assert!(
            matches!(msg, ServerMsg::SessionListResp { .. }),
            "answered, not refused: {msg:?}"
        );
    }

    #[tokio::test]
    async fn a_routed_request_id_of_the_longest_allowed_length_is_served() {
        let mut rig = RoutedRig::new();
        let id = "a".repeat(128);
        rig.request(&id);
        let (answered, msg) = rig.next_reply().await;
        assert_eq!(answered, id);
        assert!(matches!(msg, ServerMsg::SessionListResp { .. }), "{msg:?}");
        assert!(rig.opened(&id));
    }

    #[tokio::test]
    async fn a_routed_request_id_one_byte_too_long_is_dropped_without_a_reply() {
        let mut rig = RoutedRig::new();
        let id = "a".repeat(129);
        rig.request(&id);
        assert!(!rig.opened(&id), "no read was opened");
        rig.assert_silent().await;
    }

    #[tokio::test]
    async fn an_empty_routed_request_id_is_dropped_without_a_reply() {
        let mut rig = RoutedRig::new();
        rig.request("");
        assert!(!rig.opened(""), "no read was opened");
        rig.assert_silent().await;
    }

    // ── a routed attach: typed refusals, the re-check, resync ─────────────────

    #[tokio::test]
    async fn an_attach_for_an_unknown_phi_or_sensitive_focus_is_refused_typed_and_opens_nothing() {
        let mut rig = RoutedRig::new();
        rig.set_registry(vec![
            focus("cody-phi", "/code/admin-portal-feat-x"),
            focus("cody-s", "/code/blog"),
            focus("cody-b", "/code/blog"),
        ]);
        rig.env.sensitive.mark_tag("cody-s");
        for (id, tag) in [("a1", "cody-unknown"), ("a2", "cody-phi"), ("a3", "cody-s")] {
            rig.attach(id, tag);
            rig.expect_refusal(id, tag, AttachRefusal::StaysOnHost)
                .await;
            assert!(!rig.opened(id), "{tag}: no peer was opened");
        }
        rig.assert_silent().await;
    }

    /// Every frame sent upward within `wait`, in order.
    async fn upward_within(rig: &mut RoutedRig, wait: Duration) -> Vec<UplinkFrame> {
        let mut got = Vec::new();
        let end = tokio::time::Instant::now() + wait;
        while let Ok(Some(f)) = tokio::time::timeout_at(end, rig.out_rx.recv()).await {
            got.push(f);
        }
        got
    }

    #[tokio::test(start_paused = true)]
    async fn an_attach_that_asks_is_told_its_replay_is_queued_once_after_its_frames() {
        let rig = RoutedRig::new();
        rig.set_registry(vec![focus("cody-b", "/code/blog")]);
        let (feed, rx) = mpsc::unbounded_channel();
        let (out, mut out_rx) = mpsc::channel(16);
        // The attach's opening replay is in the channel before its task runs.
        feed.send(state_frame()).unwrap();
        feed.send(state_frame()).unwrap();
        let _task = tokio::spawn(serve_routed(RoutedRead {
            rx,
            replay_end: true,
            looks: None,
            attach_tag: Some("cody-b".into()),
            is_refused: false,
            reply_id: "w1".into(),
            out,
            shared: Arc::clone(&rig.shared),
            dispatch: rig.env.dispatch.clone(),
            key: "uplink:w1".into(),
            view: None,
        }));
        let mut got = Vec::new();
        for _ in 0..3 {
            got.push(out_rx.recv().await.unwrap());
        }
        assert!(
            matches!(&got[0], UplinkFrame::Reply { id, .. } if id == "w1"),
            "{got:?}"
        );
        assert!(
            matches!(&got[1], UplinkFrame::Reply { id, .. } if id == "w1"),
            "{got:?}"
        );
        assert!(
            matches!(&got[2], UplinkFrame::ReplayEnd { id } if id == "w1"),
            "{got:?}"
        );
        // A live frame later is a reply, never a second end.
        feed.send(state_frame()).unwrap();
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        while let Ok(f) = out_rx.try_recv() {
            assert!(!matches!(f, UplinkFrame::ReplayEnd { .. }), "{f:?}");
        }
    }

    #[tokio::test]
    async fn an_attach_that_does_not_ask_or_is_refused_is_never_told_of_a_replay_end() {
        let mut rig = RoutedRig::new();
        rig.set_registry(vec![focus("cody-b", "/code/blog")]);
        rig.attach("p1", "cody-b");
        handle_request_from(
            &rig.env,
            &rig.shared,
            &mut rig.routed,
            &rig.out,
            true,
            "unknown-focus".into(),
            ClientMsg::SessionAttach {
                tag: "nobody".into(),
                host: None,
                approval_cards: true,
            },
            None,
            true,
        );
        let got = upward_within(&mut rig, Duration::from_millis(2_500)).await;
        assert!(!got.is_empty(), "the attach was answered");
        assert!(
            !got.iter()
                .any(|f| matches!(f, UplinkFrame::ReplayEnd { .. })),
            "{got:?}"
        );
    }

    #[tokio::test]
    async fn a_host_that_shares_no_transcripts_refuses_every_attach_but_answers_other_reads() {
        let mut rig = RoutedRig::new();
        rig.set_registry(vec![focus("cody-b", "/code/blog")]);
        {
            let mut sh = shared_for(Egress::Personal, &rig.env.sensitive);
            sh.forwarder = sh.forwarder.with_share_transcripts(false);
            *rig.shared.lock().unwrap() = sh;
        }
        rig.attach("a1", "cody-b");
        rig.expect_refusal("a1", "cody-b", AttachRefusal::StaysOnHost)
            .await;
        assert!(!rig.opened("a1"));
        rig.request("r1");
        let (_, msg) = rig.next_reply().await;
        assert!(matches!(msg, ServerMsg::SessionListResp { .. }), "{msg:?}");
    }

    #[tokio::test]
    async fn an_attach_beyond_the_cap_is_answered_busy() {
        let mut rig = RoutedRig::new();
        rig.set_registry(vec![focus("cody-b", "/code/blog")]);
        rig.fill_to_the_cap().await;
        rig.attach("one-too-many", "cody-b");
        rig.expect_refusal("one-too-many", "cody-b", AttachRefusal::Busy)
            .await;
        assert!(!rig.opened("one-too-many"));
    }

    #[tokio::test]
    async fn a_work_satellite_answers_no_routed_read_and_opens_no_peer() {
        let mut rig = RoutedRig::new();
        rig.set_registry(vec![focus("cody-b", "/code/blog")]);
        // A crafted primary asks anyway: `personal` is false for a work host.
        for (id, msg) in [
            ("r1", ClientMsg::SessionList { host: None }),
            (
                "a1",
                ClientMsg::SessionAttach {
                    tag: "cody-b".into(),
                    host: None,
                    approval_cards: false,
                },
            ),
        ] {
            handle_request(
                &rig.env,
                &rig.shared,
                &mut rig.routed,
                &rig.out,
                false,
                id.to_string(),
                msg,
            );
            assert!(!rig.opened(id), "{id}: a work host opens no routed peer");
        }
        rig.assert_silent().await;
    }

    /// The frames of an attach, fed by hand, through `serve_routed`.
    struct AttachTask {
        feed: mpsc::UnboundedSender<ServerMsg>,
        out_rx: mpsc::Receiver<UplinkFrame>,
        out: mpsc::Sender<UplinkFrame>,
        task: tokio::task::JoinHandle<()>,
        rig: RoutedRig,
    }

    fn start_attach_task(out_capacity: usize) -> AttachTask {
        let rig = RoutedRig::new();
        rig.set_registry(vec![focus("cody-b", "/code/blog")]);
        let (feed, rx) = mpsc::unbounded_channel();
        let (out, out_rx) = mpsc::channel(out_capacity);
        let task = tokio::spawn(serve_routed(RoutedRead {
            rx,
            replay_end: false,
            looks: None,
            attach_tag: Some("cody-b".into()),
            is_refused: false,
            reply_id: "a1".into(),
            out: out.clone(),
            shared: Arc::clone(&rig.shared),
            dispatch: rig.env.dispatch.clone(),
            key: "uplink:a1".into(),
            view: None,
        }));
        AttachTask {
            feed,
            out_rx,
            out,
            task,
            rig,
        }
    }

    fn state_frame() -> ServerMsg {
        ServerMsg::SessionState {
            tag: "cody-b".into(),
            state: crate::ipc::stream_json::SessionState::Idle,
            host: None,
        }
    }

    fn reply_msg(frame: UplinkFrame) -> ServerMsg {
        match frame {
            UplinkFrame::Reply { msg, .. } => msg,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_focus_that_turns_sensitive_while_idle_is_refused_within_two_seconds() {
        let mut t = start_attach_task(8);
        t.feed.send(state_frame()).unwrap();
        assert!(matches!(
            reply_msg(t.out_rx.recv().await.unwrap()),
            ServerMsg::SessionState { .. }
        ));
        // The session is idle: no frame arrives. The focus becomes sensitive.
        t.rig.env.sensitive.mark_tag("cody-b");
        tokio::time::sleep(Duration::from_millis(1900)).await;
        match reply_msg(t.out_rx.try_recv().expect("refused within 2 s")) {
            ServerMsg::SessionAttachRefused { reason, .. } => {
                assert_eq!(reason, AttachRefusal::StaysOnHost)
            }
            other => panic!("{other:?}"),
        }
        assert!(t.task.await.is_ok(), "the read ended");
        // And nothing more is sent for it.
        let _ = t.feed.send(state_frame());
        assert!(t.out_rx.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_focus_that_turns_phi_scoped_is_refused_on_its_next_frame() {
        let mut t = start_attach_task(8);
        t.rig
            .set_registry(vec![focus("cody-b", "/code/admin-portal-feat-x")]);
        t.feed.send(state_frame()).unwrap();
        match reply_msg(t.out_rx.recv().await.unwrap()) {
            ServerMsg::SessionAttachRefused { reason, .. } => {
                assert_eq!(reason, AttachRefusal::StaysOnHost)
            }
            other => panic!("the frame must not be sent: {other:?}"),
        }
        assert!(t.out_rx.try_recv().is_err(), "no transcript frame follows");
    }

    #[tokio::test(start_paused = true)]
    async fn a_dropped_reply_ends_the_attach_with_resync_once_there_is_room() {
        let mut t = start_attach_task(1);
        // The uplink queue is full of something else.
        t.out
            .try_send(UplinkFrame::Reply {
                id: "other".into(),
                msg: ServerMsg::Pong,
            })
            .unwrap();
        t.feed.send(state_frame()).unwrap(); // dropped: the gap
        t.feed.send(state_frame()).unwrap(); // no room for the refusal yet
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        assert!(!t.task.is_finished(), "waiting for room");
        // Room again: the refusal goes out (on the next tick) and the read ends.
        assert!(matches!(
            reply_msg(t.out_rx.recv().await.unwrap()),
            ServerMsg::Pong
        ));
        tokio::time::sleep(Duration::from_millis(1100)).await;
        match reply_msg(t.out_rx.try_recv().expect("the resync refusal")) {
            ServerMsg::SessionAttachRefused { reason, tag, .. } => {
                assert_eq!((reason, tag.as_str()), (AttachRefusal::Resync, "cody-b"))
            }
            other => panic!("{other:?}"),
        }
        t.task.await.unwrap();
        assert!(t.out_rx.try_recv().is_err(), "nothing after the resync");
    }

    #[tokio::test(start_paused = true)]
    async fn an_attach_that_finds_no_room_for_the_resync_ends_silently_after_the_ttl() {
        let mut t = start_attach_task(1);
        t.out
            .try_send(UplinkFrame::Reply {
                id: "other".into(),
                msg: ServerMsg::Pong,
            })
            .unwrap();
        t.feed.send(state_frame()).unwrap();
        tokio::time::sleep(ROUTED_TTL + Duration::from_secs(2)).await;
        assert!(t.task.is_finished(), "gave up");
        // Only the filler is in the queue: no refusal was ever sent.
        assert!(matches!(
            reply_msg(t.out_rx.try_recv().unwrap()),
            ServerMsg::Pong
        ));
        assert!(t.out_rx.try_recv().is_err());
    }

    // ── a pairing cancel is not lost to a full queue ──────────────────────────

    /// A relay whose uplink queue holds one frame and is full, with a pairing
    /// open for `conn-1`. The queue's sender and receiver are returned.
    fn relay_with_a_pairing_and_a_full_queue() -> (
        Arc<UplinkRelay>,
        mpsc::Sender<UplinkFrame>,
        mpsc::Receiver<UplinkFrame>,
    ) {
        let relay = UplinkRelay::new(SatelliteAdmin::Full);
        let (up_tx, mut up_rx) = mpsc::channel(1);
        relay.set_up(Some(up_tx.clone()));
        level(&relay, SatelliteAdmin::Full);
        let (tx, _rx) = mpsc::unbounded_channel();
        relay.relay_verb(
            ClientMsg::DevicePairStart {
                request_id: "a".into(),
                name_hint: None,
                satellite: None,
                admin: None,
                egress: None,
                origin: None,
            },
            "conn-1",
            &tx,
        );
        let UplinkFrame::Client {
            msg: ClientMsg::DevicePairStart { request_id, .. },
        } = up_rx.try_recv().unwrap()
        else {
            panic!("expected a relayed DevicePairStart")
        };
        relay.from_primary(ServerMsg::DevicePairing {
            request_id,
            pairing_id: "p1".into(),
            code: "123456".into(),
            server_url: "nostromo://pair?v=1&host=h&port=1&code=123456".into(),
            expires_at: chrono::Utc::now(),
            server_fingerprint: None,
        });
        // The queue is now full of something else.
        up_tx
            .try_send(UplinkFrame::Client {
                msg: ClientMsg::Ping,
            })
            .unwrap();
        (relay, up_tx, up_rx)
    }

    #[tokio::test(start_paused = true)]
    async fn a_pairing_cancel_that_finds_the_queue_full_is_sent_once_room_appears() {
        let (relay, _up_tx, mut up_rx) = relay_with_a_pairing_and_a_full_queue();
        relay.drop_connection("conn-1");
        // The socket drains: first what was queued, then the cancel.
        assert!(matches!(
            up_rx.recv().await,
            Some(UplinkFrame::Client {
                msg: ClientMsg::Ping
            })
        ));
        let next = tokio::time::timeout(Duration::from_secs(5), up_rx.recv())
            .await
            .expect("the cancel was not lost to the full queue");
        match next {
            Some(UplinkFrame::Client {
                msg:
                    ClientMsg::DevicePairCancel {
                        pairing_id, origin, ..
                    },
            }) => {
                assert_eq!(pairing_id, "p1");
                assert_eq!(origin.as_deref(), Some("conn-1"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_pairing_cancel_is_given_up_when_the_queue_stays_full_past_the_wait() {
        let (relay, _up_tx, mut up_rx) = relay_with_a_pairing_and_a_full_queue();
        relay.drop_connection("conn-1");
        tokio::time::sleep(CANCEL_WAIT + Duration::from_secs(1)).await;
        // Room appears only now: the cancel is not still waiting for it.
        assert!(matches!(
            up_rx.recv().await,
            Some(UplinkFrame::Client {
                msg: ClientMsg::Ping
            })
        ));
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        let late = up_rx.try_recv();
        assert!(late.is_err(), "a cancel waits for ever: {late:?}");
    }

    // ── the gitdir cache ──────────────────────────────────────────────────────

    fn file_id(len: u64) -> GitFileId {
        GitFileId {
            len,
            modified: Some(std::time::UNIX_EPOCH + Duration::from_secs(1_000)),
            inode: Some(7),
            changed: Some((1_000, 0)),
        }
    }

    /// One `get_or_read` of `dir` whose `.git` file is `id`, where the disk
    /// says `on_disk`; the number of reads that reached the disk is `reads`.
    fn lookup(
        cache: &mut GitdirCache,
        dir: &str,
        id: &GitFileId,
        on_disk: Option<&str>,
        reads: &std::cell::Cell<u32>,
    ) -> Option<String> {
        cache.get_or_read(dir, id, |_| {
            reads.set(reads.get() + 1);
            on_disk.map(String::from)
        })
    }

    #[test]
    fn a_gitdir_is_read_once_for_as_long_as_the_git_file_keeps_its_identity() {
        let mut cache = GitdirCache::default();
        let reads = std::cell::Cell::new(0);
        let id = file_id(40);
        assert_eq!(
            lookup(&mut cache, "/w", &id, Some("/a/.git/worktrees/w"), &reads).as_deref(),
            Some("/a/.git/worktrees/w")
        );
        // The same file version: the disk is not asked again, whatever it says.
        for _ in 0..3 {
            assert_eq!(
                lookup(&mut cache, "/w", &id, Some("/b/.git/worktrees/w"), &reads).as_deref(),
                Some("/a/.git/worktrees/w")
            );
        }
        assert_eq!(reads.get(), 1);
        // A file with no `gitdir:` line is remembered as that, too.
        assert_eq!(lookup(&mut cache, "/n", &id, None, &reads), None);
        assert_eq!(lookup(&mut cache, "/n", &id, Some("/c"), &reads), None);
        assert_eq!(reads.get(), 2);
    }

    #[test]
    fn a_gitdir_is_read_again_when_the_git_file_changes_in_length_time_inode_or_status_change() {
        let mut cache = GitdirCache::default();
        let reads = std::cell::Cell::new(0);
        let first = file_id(40);
        // Each version differs from the one before in exactly one respect.
        let longer = GitFileId {
            len: 41,
            ..first.clone()
        };
        let later = GitFileId {
            modified: Some(std::time::UNIX_EPOCH + Duration::from_secs(1_001)),
            ..longer.clone()
        };
        let replaced = GitFileId {
            inode: Some(8),
            ..later.clone()
        };
        // Same length, same modification time, same inode: a rewrite in place
        // within one clock tick still moves the status-change time.
        let rewritten = GitFileId {
            changed: Some((1_000, 500)),
            ..replaced.clone()
        };
        let mut expected_reads = 0;
        for (n, id) in [first, longer, later, replaced, rewritten]
            .iter()
            .enumerate()
        {
            let on_disk = format!("/a/.git/worktrees/v{n}");
            expected_reads += 1;
            assert_eq!(
                lookup(&mut cache, "/w", id, Some(&on_disk), &reads).as_deref(),
                Some(on_disk.as_str()),
                "version {n} is read at once"
            );
            assert_eq!(reads.get(), expected_reads, "version {n}");
            // And is then remembered.
            lookup(&mut cache, "/w", id, Some("/elsewhere"), &reads);
            assert_eq!(reads.get(), expected_reads, "version {n} is remembered");
        }
    }

    #[test]
    fn the_gitdir_cache_starts_over_at_the_513th_directory_and_stays_bounded() {
        let mut cache = GitdirCache::default();
        let reads = std::cell::Cell::new(0);
        let id = file_id(40);
        let dir = |i: usize| format!("/d{i}");
        for i in 0..GITDIR_CACHE_MAX {
            lookup(&mut cache, &dir(i), &id, None, &reads);
        }
        assert_eq!(reads.get() as usize, GITDIR_CACHE_MAX);
        // All of them are remembered.
        lookup(&mut cache, &dir(0), &id, None, &reads);
        assert_eq!(reads.get() as usize, GITDIR_CACHE_MAX);
        // The 513th restarts the cache: it is remembered, the others are not.
        lookup(&mut cache, &dir(GITDIR_CACHE_MAX), &id, None, &reads);
        assert!(cache.entries.len() <= GITDIR_CACHE_MAX);
        let after_restart = reads.get();
        lookup(&mut cache, &dir(GITDIR_CACHE_MAX), &id, None, &reads);
        assert_eq!(reads.get(), after_restart, "the newest is still remembered");
        lookup(&mut cache, &dir(1), &id, None, &reads);
        assert_eq!(
            reads.get(),
            after_restart + 1,
            "the older ones were dropped"
        );
        // Never more than the bound, however many directories pass.
        for i in 0..3 * GITDIR_CACHE_MAX {
            lookup(&mut cache, &dir(10_000 + i), &id, None, &reads);
            assert!(cache.entries.len() <= GITDIR_CACHE_MAX);
        }
    }

    #[test]
    fn a_git_file_id_exists_only_for_a_small_regular_file_and_follows_rewrites() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().to_str().unwrap();
        let git = dir.path().join(".git");
        assert_eq!(GitFileId::of(d), None, "no .git at all");
        std::fs::create_dir(&git).unwrap();
        assert_eq!(GitFileId::of(d), None, "a .git directory is not a pointer");
        std::fs::remove_dir(&git).unwrap();
        std::fs::write(&git, vec![b'x'; 4097]).unwrap();
        assert_eq!(GitFileId::of(d), None, "over 4096 bytes is not read");
        std::fs::write(&git, "gitdir: /a/.git/worktrees/w\n").unwrap();
        let short = GitFileId::of(d).expect("a small file has an identity");
        assert_eq!(
            GitFileId::of(d),
            Some(short.clone()),
            "stable while untouched"
        );
        std::fs::write(&git, "gitdir: /a/.git/worktrees/wider-name\n").unwrap();
        let longer = GitFileId::of(d).expect("still a small file");
        assert_ne!(longer, short, "a rewrite with another length is another id");
    }

    #[test]
    fn classifying_a_worktree_goes_through_the_gitdir_cache() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path().join("scratch-checkout");
        std::fs::create_dir_all(&wt).unwrap();
        let git_file = wt.join(".git");
        let wt_str = wt.to_str().unwrap().to_string();
        std::fs::write(&git_file, "gitdir: /x/admin-portal/.git/worktrees/w\n").unwrap();
        let meta = focus("cody-w", &wt_str);
        let mut scope = PhiScope::new(vec!["admin-portal".into()]);
        scope.refresh(std::slice::from_ref(&meta));
        assert!(!scope.tag_is_shareable("cody-w"), "withheld: PHI worktree");
        // What was read is remembered under the directory.
        {
            let cache = scope.gitdirs.lock().unwrap();
            assert_eq!(cache.entries.len(), 1);
            assert_eq!(
                cache.entries[&wt_str].1.as_deref(),
                Some("/x/admin-portal/.git/worktrees/w")
            );
        }
        // The next classification of the unchanged file uses that memory: an
        // answer planted in it is the one acted on.
        scope
            .gitdirs
            .lock()
            .unwrap()
            .entries
            .get_mut(&wt_str)
            .unwrap()
            .1 = Some("/x/blog/.git/worktrees/w".into());
        scope.refresh(std::slice::from_ref(&meta));
        assert!(
            scope.tag_is_shareable("cody-w"),
            "the remembered answer was used, not the file read again"
        );
        // A rewritten file is read again at once, with nothing to wait for.
        std::fs::write(
            &git_file,
            "gitdir: /x/admin-portal/.git/worktrees/another-name\n",
        )
        .unwrap();
        scope.refresh(std::slice::from_ref(&meta));
        assert!(!scope.tag_is_shareable("cody-w"), "the new pointer is seen");
        // And a file that is gone is not remembered into existence.
        std::fs::remove_file(&git_file).unwrap();
        scope.refresh(std::slice::from_ref(&meta));
        assert!(scope.tag_is_shareable("cody-w"), "no pointer, no PHI by it");
    }

    /// The one frame a `devices` follower is sent when the uplink goes down.
    fn is_unsolicited_unreachable(m: &ServerMsg) -> bool {
        matches!(
            m,
            ServerMsg::DeviceAdminError { request_id, reason }
                if request_id.is_empty() && reason == SERVER_UNREACHABLE
        )
    }

    #[test]
    fn a_devices_follower_is_told_server_unreachable_when_the_uplink_drops() {
        let (relay, _up, _tx, _rx) = relay_pair(SatelliteAdmin::Full);
        let (sub_tx, mut sub_rx) = mpsc::unbounded_channel();
        relay.subscribe_devices("s", &sub_tx);
        assert!(sub_rx.try_recv().is_err(), "nothing yet: the uplink is up");
        relay.set_up(None);
        let first = sub_rx.try_recv().expect("told that the server is gone");
        assert!(is_unsolicited_unreachable(&first), "{first:?}");
        assert!(sub_rx.try_recv().is_err(), "told once, and only that");
    }

    #[test]
    fn every_follower_is_told_but_a_connection_that_went_away_is_not() {
        let (relay, _up, _tx, _rx) = relay_pair(SatelliteAdmin::Full);
        let (a_tx, mut a_rx) = mpsc::unbounded_channel();
        let (b_tx, mut b_rx) = mpsc::unbounded_channel();
        let (gone_tx, mut gone_rx) = mpsc::unbounded_channel();
        relay.subscribe_devices("a", &a_tx);
        relay.subscribe_devices("b", &b_tx);
        relay.subscribe_devices("gone", &gone_tx);
        relay.drop_connection("gone");
        relay.set_up(None);
        for rx in [&mut a_rx, &mut b_rx] {
            let m = rx.try_recv().expect("each follower is told");
            assert!(is_unsolicited_unreachable(&m), "{m:?}");
            assert!(rx.try_recv().is_err());
        }
        assert!(
            gone_rx.try_recv().is_err(),
            "a closed follower hears nothing"
        );
    }

    #[test]
    fn followers_hear_nothing_when_an_uplink_that_never_was_up_is_reported_down() {
        let relay = UplinkRelay::new(SatelliteAdmin::Full);
        let (sub_tx, mut sub_rx) = mpsc::unbounded_channel();
        relay.subscribe_devices("s", &sub_tx);
        relay.set_up(None);
        assert!(
            sub_rx.try_recv().is_err(),
            "it was never up, so nothing fell"
        );
    }

    #[test]
    fn a_second_down_report_tells_the_followers_nothing_more() {
        let (relay, _up, _tx, _rx) = relay_pair(SatelliteAdmin::Full);
        let (sub_tx, mut sub_rx) = mpsc::unbounded_channel();
        relay.subscribe_devices("s", &sub_tx);
        relay.set_up(None);
        let m = sub_rx.try_recv().expect("told on the way down");
        assert!(is_unsolicited_unreachable(&m), "{m:?}");
        relay.set_up(None);
        assert!(sub_rx.try_recv().is_err(), "already down: nothing new");
    }

    #[test]
    fn a_follower_is_told_again_each_time_a_reconnected_uplink_drops_again() {
        let (relay, _up, _tx, _rx) = relay_pair(SatelliteAdmin::Full);
        let (sub_tx, mut sub_rx) = mpsc::unbounded_channel();
        relay.subscribe_devices("s", &sub_tx);
        relay.set_up(None);
        assert!(is_unsolicited_unreachable(&sub_rx.try_recv().unwrap()));
        let (up_tx, _up_rx) = mpsc::channel(64);
        relay.set_up(Some(up_tx));
        relay.set_up(None);
        let m = sub_rx.try_recv().expect("the second drop is told too");
        assert!(is_unsolicited_unreachable(&m), "{m:?}");
    }

    #[test]
    fn a_follower_is_not_sent_anything_when_the_uplink_comes_up() {
        let relay = UplinkRelay::new(SatelliteAdmin::Full);
        let (sub_tx, mut sub_rx) = mpsc::unbounded_channel();
        relay.subscribe_devices("s", &sub_tx);
        let (up_tx, _up_rx) = mpsc::channel(64);
        relay.set_up(Some(up_tx));
        assert!(
            sub_rx.try_recv().is_err(),
            "a connect says nothing until the primary speaks"
        );
    }

    #[test]
    fn the_unreachable_notice_is_the_device_admin_error_shape_the_mac_decodes() {
        let frame = ServerMsg::DeviceAdminError {
            request_id: String::new(),
            reason: SERVER_UNREACHABLE.to_string(),
        };
        assert_eq!(
            serde_json::to_value(&frame).unwrap(),
            serde_json::json!({
                "type": "device_admin_error",
                "request_id": "",
                "reason": "server_unreachable",
            })
        );
        let back: ServerMsg = serde_json::from_str(
            r#"{"type":"device_admin_error","request_id":"","reason":"server_unreachable"}"#,
        )
        .unwrap();
        assert!(is_unsolicited_unreachable(&back), "{back:?}");
    }

    // ── the session's own idle check, on the wall clock ───────────────────────

    /// A primary that welcomes the satellite, then says nothing and holds the
    /// socket open for ever. Counts the connections that got as far as the
    /// satellite's `subscribe` (a live session).
    async fn silent_primary() -> (
        String,
        Arc<std::sync::atomic::AtomicUsize>,
        tokio::task::JoinHandle<()>,
    ) {
        use std::sync::atomic::AtomicUsize;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/uplink", listener.local_addr().unwrap());
        let live = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&live);
        let task = tokio::spawn(async move {
            let mut held = tokio::task::JoinSet::new();
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    return;
                };
                let counted = Arc::clone(&counted);
                held.spawn(async move {
                    let Ok(mut ws) = tokio_tungstenite::accept_async(sock).await else {
                        return;
                    };
                    while let Some(Ok(frame)) = ws.next().await {
                        let Message::Text(t) = frame else { continue };
                        let v: serde_json::Value = serde_json::from_str(&t).unwrap();
                        match v["msg"]["type"].as_str() {
                            Some("hello") => {
                                let welcome = serde_json::json!({"uplink": "server", "msg": {
                                    "type": "welcome", "protocol_version": PROTOCOL_VERSION,
                                    "daemon_pid": 1, "features": ["uplink"],
                                }});
                                if ws.send(Message::Text(welcome.to_string())).await.is_err() {
                                    return;
                                }
                            }
                            Some("subscribe") => {
                                counted.fetch_add(1, Ordering::SeqCst);
                            }
                            _ => {}
                        }
                    }
                });
            }
        });
        (url, live, task)
    }

    async fn wait_for_count(
        what: &str,
        n: &std::sync::atomic::AtomicUsize,
        at_least: usize,
        within: Duration,
    ) {
        let started = std::time::Instant::now();
        while n.load(Ordering::SeqCst) < at_least {
            assert!(
                started.elapsed() < within,
                "{what}: still {} after {within:?}",
                n.load(Ordering::SeqCst)
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn a_connected_session_ends_and_redials_when_the_machine_slept_past_the_idle_limit() {
        let (url, sessions, primary) = silent_primary().await;
        let mut rig = RoutedRig::new();
        let token_path = rig._dir.path().join("uplink-token");
        crate::uplink_cli::write_token(&token_path, "secret-token").unwrap();
        rig.env.setup.uplink.url = url;
        rig.env.setup.uplink.token_path = token_path;
        // An idle limit the real test never gets near: only the wall clock can
        // call this session idle.
        rig.env.timings = UplinkTimings {
            connect: Duration::from_secs(2),
            welcome: Duration::from_secs(2),
            send: Duration::from_secs(2),
            close: Duration::from_millis(200),
            idle: Duration::from_secs(30),
            guard_tick: Duration::from_millis(50),
            ..UplinkTimings::default()
        };

        let jump = Arc::new(AtomicU64::new(0));
        let base = SystemTime::now();
        let moved = Arc::clone(&jump);
        let live = Liveness::new(
            Clock(Arc::new(move || {
                SystemTime::now().max(base) + Duration::from_secs(moved.load(Ordering::SeqCst))
            })),
            TEST_SLACK,
        );

        let driver = async {
            wait_for_count("the first session", &sessions, 1, Duration::from_secs(5)).await;
            // Quiet, and nowhere near idle by the monotonic clock: it stays up.
            tokio::time::sleep(Duration::from_millis(600)).await;
            assert_eq!(
                sessions.load(Ordering::SeqCst),
                1,
                "redialled with no cause"
            );
            // The machine sleeps for an hour: the wall clock moves, the
            // monotonic one barely does.
            jump.store(3600, Ordering::SeqCst);
            wait_for_count(
                "a redial after the machine slept while connected",
                &sessions,
                2,
                Duration::from_secs(5),
            )
            .await;
        };
        tokio::select! {
            _ = reconnect_loop(|| run_session(&rig.env, &rig.shared, &live), &live, TEST_SLACK) => {
                panic!("the reconnect loop ended")
            }
            _ = driver => {}
        }
        primary.abort();
    }

    // ── a panic under the shared lock ─────────────────────────────────────────

    #[tokio::test(start_paused = true)]
    async fn a_panic_under_the_shared_lock_is_logged_and_publishing_resumes() {
        let (logs, _guard) = capture_logs();
        let rig = RoutedRig::new();
        rig.set_registry(vec![focus("cody-b", "/code/blog")]);
        let (pub_tx, mut pub_rx) = mpsc::channel(8);
        {
            let mut sh = lock_shared(&rig.shared);
            sh.publish = Some(pub_tx);
            sh.panic_next_publish = true;
        }
        let task = tokio::spawn(supervised_task("filter", {
            let tx = rig.env.tx.clone();
            let shared = Arc::clone(&rig.shared);
            let dispatch = rig.env.dispatch.clone();
            move || filter_task(tx.subscribe(), Arc::clone(&shared), dispatch.clone())
        }));
        tokio::time::sleep(Duration::from_millis(10)).await;

        // The first broadcast panics the task while it holds the lock.
        rig.env.tx.send(pending("cody-b")).unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(
            rig.shared.is_poisoned(),
            "set-up: the panic poisoned the lock"
        );
        assert!(pub_rx.try_recv().is_err(), "set-up: nothing was published");

        // The supervisor restarts the task after its backoff; the next
        // broadcast is published, through a lock that was recovered.
        tokio::time::sleep(BACKOFF_START * 2).await;
        rig.env.tx.send(pending("cody-b")).unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        match pub_rx.try_recv() {
            Ok(UplinkFrame::Publish { .. }) => {}
            other => panic!("publishing did not resume after a panic under the lock: {other:?}"),
        }
        let text = logs.text();
        assert!(text.contains("uplink filter task panicked"), "{text}");
        assert!(
            text.contains("injected panic under the shared lock"),
            "{text}"
        );
        assert!(text.contains("poisoned"), "{text}");
        task.abort();
    }

    #[test]
    fn a_session_start_after_a_panic_under_the_shared_lock_does_not_panic_again() {
        let tags = SensitiveTags::default();
        let shared = Arc::new(Mutex::new(shared_for(Egress::Personal, &tags)));
        let poisoner = Arc::clone(&shared);
        let _ = std::thread::spawn(move || {
            let _held = poisoner.lock().unwrap();
            panic!("a panic under the shared lock");
        })
        .join();
        assert!(shared.is_poisoned(), "set-up");
        // What `run_session` does at its start, and what `Admitted` does at its end.
        assert!(lock_shared(&shared).replay().is_empty());
        lock_shared(&shared).publish = None;
        assert!(
            !shared.is_poisoned(),
            "recovered, so later users lock cleanly"
        );
    }

    // ── one dial for one wake ─────────────────────────────────────────────────

    #[tokio::test(start_paused = true)]
    async fn a_wake_the_loop_already_redialled_for_is_not_redialled_again_by_the_watchdog() {
        use std::sync::atomic::AtomicUsize;
        struct Dropped(Arc<AtomicUsize>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        let jump = Arc::new(AtomicU64::new(0));
        let live = paused_live(&jump);
        let starts = Arc::new(AtomicUsize::new(0));
        let cancelled = Arc::new(AtomicUsize::new(0));
        let (seen, gone) = (Arc::clone(&starts), Arc::clone(&cancelled));
        let looping = Arc::clone(&live);
        // The first attempt ends `NoUplink` (a ten minute wait by the clock);
        // every later one hangs in its dial.
        let task = tokio::spawn(async move {
            reconnect_loop(
                move || {
                    let n = seen.fetch_add(1, Ordering::SeqCst);
                    let gone = Arc::clone(&gone);
                    async move {
                        if n == 0 {
                            return SessionEnd::NoUplink;
                        }
                        let _guard = Dropped(gone);
                        std::future::pending::<SessionEnd>().await
                    }
                },
                &looping,
                TEST_SLACK,
            )
            .await
        });
        // The watchdog's ticks (16 s, 31 s, ..., 106 s) fall between the
        // loop's own five-second wall polls.
        tokio::time::sleep(Duration::from_secs(1)).await;
        let dog = tokio::spawn(watchdog(Arc::clone(&live), WATCHDOG_TICK, TEST_SLACK));
        tokio::time::sleep(Duration::from_secs(99)).await;
        assert_eq!(starts.load(Ordering::SeqCst), 1, "set-up: still waiting");

        // The machine sleeps for an hour. The loop's wait ends on the wall
        // clock first (at 105 s) and it dials; the watchdog's tick (106 s)
        // then sees the clock jump.
        jump.store(3600, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert_eq!(
            starts.load(Ordering::SeqCst),
            2,
            "the loop dialled on waking"
        );
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(
            (
                starts.load(Ordering::SeqCst),
                cancelled.load(Ordering::SeqCst)
            ),
            (2, 0),
            "the watchdog cancelled the dial the loop had just started for the same wake"
        );
        task.abort();
        dog.abort();
    }

    // ── a big job list is bounded to what the primary accepts ────────────────

    use crate::ipc::uplink_jobs_cap::{JOBS_FRAME_BUDGET, PRIMARY_PUBLISH_CAP};

    /// A job shaped like a real one (about 7 KB on the wire) in `state`, finished
    /// (or created, for an unfinished one) `age_hours` ago.
    fn heavy_job(id: &str, state: &str, repo: &str, age_hours: i64) -> crate::mother::MotherJob {
        let at = chrono::Utc::now() - chrono::Duration::hours(age_hours);
        let finished = matches!(state, "succeeded" | "cancelled" | "failed");
        let phase = serde_json::json!({
            "agent": "cody", "request_type": "implement", "state": "succeeded",
            "started_at": "2026-12-01T10:00:00Z", "finished_at": "2026-12-01T10:20:00Z",
            "findings": 3,
        });
        let mut job: crate::mother::MotherJob = serde_json::from_value(serde_json::json!({
            "id": id, "state": state, "repo": repo, "isolation": "worktree",
            "title": format!("Make the satellite queue survive a very long backlog of finished work ({id}) \
                              without the primary dropping its frame on the floor, with a tail of words"),
            "plan_path": format!("/Users/dev/.mother/plans/{id}.md"),
            "adherence_notes": "Reviewed the diff against the plan and found it consistent. ".repeat(44),
            "adherence_status": "passed", "current_tier": "tier2",
            "current_activity": "running the cargo test gate", "kind": "pipeline",
            "phases": [phase.clone(), phase.clone(), phase.clone()],
            "cycles": [{"cycle": 1, "phases": [phase.clone(), phase.clone()]},
                       {"cycle": 2, "phases": [phase.clone(), phase]}],
            "pr_url": format!("https://github.com/example/blog/pull/{}", id.len()),
            "activity": "gating", "crew": {"gates": {}},
            "gates": {"status": "passed", "results": (0..6).map(|n| serde_json::json!({
                "name": format!("gate-{n}"), "result": "passed", "blocking": true})).collect::<Vec<_>>()},
            "review_wave": {"status": "done", "lenses": (0..4).map(|n| serde_json::json!({
                "reviewer": format!("perri-{n}"), "lens": "correctness", "state": "done",
                "findings": {"blocking": 0, "advisory": 1}})).collect::<Vec<_>>()},
            "progress": {"pct": 80, "label": "reviewing", "stage": "review"},
        }))
        .unwrap();
        job.created_at = Some(at - chrono::Duration::hours(2));
        if finished {
            job.finished_at = Some(at);
        }
        job
    }

    /// `old` finished jobs (all more than two days old) and 60 jobs that are
    /// not finished, in a scrambled order. Ids: `old-NNNN`, `live-NNNN`.
    fn heavy_queue(old: usize) -> Vec<crate::mother::MotherJob> {
        let mut v: Vec<_> = (0..old)
            .map(|i| {
                heavy_job(
                    &format!("old-{i:04}"),
                    "succeeded",
                    "/code/blog",
                    50 + i as i64 * 2,
                )
            })
            .collect();
        for i in 0..60 {
            let state = [
                "running", "ready", "queued", "awaiting", "paused", "blocked",
            ][i % 6];
            v.push(heavy_job(&format!("live-{i:04}"), state, "/code/blog", 70));
        }
        let len = v.len();
        let mut slots: Vec<_> = v.into_iter().map(Some).collect();
        (0..len)
            .map(|k| slots[(k * 7) % len].take().unwrap())
            .collect()
    }

    fn heavy_msg(jobs: Vec<crate::mother::MotherJob>) -> ServerMsg {
        ServerMsg::MotherJobs { jobs, host: None }
    }

    fn wire(msg: &ServerMsg) -> String {
        serde_json::to_string(&crate::ipc::uplink_wire::UplinkFrame::Publish { msg: msg.clone() })
            .unwrap()
    }

    fn job_ids_of(msg: &ServerMsg) -> Vec<String> {
        match msg {
            ServerMsg::MotherJobs { jobs, .. } => jobs.iter().map(|j| j.id.clone()).collect(),
            other => panic!("{other:?}"),
        }
    }

    fn warn_lines(logs: &LogBuf) -> Vec<String> {
        logs.text()
            .lines()
            .filter(|l| l.contains("WARN"))
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn a_personal_satellites_four_hundred_job_queue_fits_the_primarys_publish_cap() {
        let queue = heavy_queue(340);
        assert_eq!(queue.len(), 400);
        assert!(
            wire(&heavy_msg(queue.clone())).len() > PRIMARY_PUBLISH_CAP,
            "set-up: the raw frame is over the cap"
        );
        let mut f = forwarder(Egress::Personal);
        let out = f.publish(heavy_msg(queue)).expect("the queue is published");
        let bytes = wire(&out).len();
        assert!(bytes < PRIMARY_PUBLISH_CAP, "{bytes} bytes on the wire");
        assert_eq!(server_msg_host(&out), Some(Some("kobe")));
        let ids = job_ids_of(&out);
        for i in 0..60 {
            let id = format!("live-{i:04}");
            assert!(ids.contains(&id), "{id} was lost");
        }
        assert!(
            ids.iter().any(|i| i.starts_with("old-")),
            "the newest finished work still goes up"
        );
        assert!(ids.len() < 400, "something old was left out");
        // And the primary's own check takes it.
        let record = SatelliteRecord {
            name: "kobe".into(),
            egress: Egress::Personal,
        };
        assert!(ingest_from_satellite(&record, out, &SensitiveTags::default()).is_ok());
    }

    #[test]
    fn the_retained_frame_replayed_after_a_reconnect_is_the_same_bounded_frame() {
        let queue = heavy_queue(340);
        let mut f = forwarder(Egress::Personal);
        let live = f.publish(heavy_msg(queue.clone())).unwrap();
        let replay = f.republish(heavy_msg(queue)).unwrap();
        assert!(wire(&replay).len() < PRIMARY_PUBLISH_CAP);
        assert_eq!(wire(&live), wire(&replay));
    }

    #[test]
    fn only_the_frame_sent_up_is_bounded_the_retained_broadcast_stays_whole() {
        // The satellite's own clients are sent the broadcast itself; the uplink
        // keeps that frame, untouched, for the replay, and bounds a copy.
        let queue = heavy_queue(340);
        let mut shared = Shared::new(forwarder(Egress::Personal), std::sync::Weak::new());
        let out = shared.on_broadcast(heavy_msg(queue.clone())).unwrap();
        assert!(job_ids_of(&out).len() < 400);
        let retained = shared
            .cache
            .get("mother_jobs")
            .expect("retained for replay");
        assert_eq!(wire(retained), wire(&heavy_msg(queue)));
        let replayed = shared.replay();
        assert_eq!(replayed.len(), 1);
        assert_eq!(wire(&replayed[0]), wire(&out));
    }

    #[test]
    fn a_small_queue_goes_up_slimmed_but_whole() {
        let queue: Vec<_> = (0..5)
            .map(|i| heavy_job(&format!("job-{i}"), "running", "/code/blog", 3))
            .collect();
        let (logs, _guard) = capture_logs();
        let mut f = forwarder(Egress::Personal);
        let out = f.publish(heavy_msg(queue)).unwrap();
        assert_eq!(
            job_ids_of(&out),
            ["job-0", "job-1", "job-2", "job-3", "job-4"]
        );
        match out {
            ServerMsg::MotherJobs { jobs, .. } => {
                assert!(jobs
                    .iter()
                    .all(|j| j.adherence_notes.is_none() && j.phases.is_empty()));
                assert!(jobs
                    .iter()
                    .all(|j| j.gates.is_some() && j.title.starts_with("Make the")));
            }
            other => panic!("{other:?}"),
        }
        assert!(warn_lines(&logs).is_empty(), "{}", logs.text());
    }

    #[test]
    fn a_live_jobs_progress_moving_the_trim_by_a_job_is_not_warned_again() {
        let (logs, _guard) = capture_logs();
        let mut queue = heavy_queue(340);
        let mut f = forwarder(Egress::Personal);
        let before = job_ids_of(&f.publish(heavy_msg(queue.clone())).unwrap()).len();
        // A running job's title grows by about one old job's worth of bytes.
        let live = queue.iter_mut().find(|j| j.id == "live-0000").unwrap();
        live.title.push_str(&"x".repeat(3_000));
        let after = job_ids_of(&f.publish(heavy_msg(queue)).unwrap()).len();
        assert!(after < before, "set-up: one more old job was left out");
        assert_eq!(warn_lines(&logs).len(), 1, "{}", logs.text());
    }

    #[test]
    fn the_trim_is_warned_about_once_with_counts_and_no_job_content() {
        let (logs, _guard) = capture_logs();
        let queue = heavy_queue(340);
        let mut f = forwarder(Egress::Personal);
        f.publish(heavy_msg(queue.clone())).unwrap();
        f.publish(heavy_msg(queue.clone())).unwrap();
        f.republish(heavy_msg(queue.clone())).unwrap();
        let warns = warn_lines(&logs);
        assert_eq!(warns.len(), 1, "{warns:#?}");
        let line = &warns[0];
        assert!(line.contains("400"), "the count of jobs in: {line}");
        assert!(
            line.contains(&JOBS_FRAME_BUDGET.to_string()),
            "the budget: {line}"
        );
        for secret in [
            "old-",
            "live-",
            "/code/blog",
            "satellite queue",
            "Reviewed the diff",
            "github.com",
            "/plans/",
        ] {
            assert!(!line.contains(secret), "{secret} leaked into: {line}");
        }

        // A different queue is a different trim: it warns again, once.
        let mut bigger = queue;
        bigger.push(heavy_job("old-extra", "succeeded", "/code/blog", 500));
        f.publish(heavy_msg(bigger.clone())).unwrap();
        f.republish(heavy_msg(bigger)).unwrap();
        assert_eq!(warn_lines(&logs).len(), 2, "{}", logs.text());
    }

    #[test]
    fn phi_work_is_withheld_before_and_whatever_the_size() {
        // Small frame.
        let mut f = forwarder(Egress::Personal);
        let out = f
            .publish(heavy_msg(vec![
                heavy_job("phi-small", "running", "/code/admin-portal", 3),
                heavy_job("ok-small", "running", "/code/blog", 3),
            ]))
            .unwrap();
        assert_eq!(job_ids_of(&out), ["ok-small"]);

        // Oversized frame: a PHI job that is not even finished is still absent,
        // and its text is nowhere in what is sent.
        let mut queue = heavy_queue(340);
        queue.push(heavy_job("phi-big", "running", "/code/referral-monitor", 3));
        queue.push(heavy_job("phi-old", "succeeded", "/code/admin-portal", 90));
        let out = f.publish(heavy_msg(queue)).unwrap();
        let ids = job_ids_of(&out);
        assert!(!ids.iter().any(|i| i.starts_with("phi-")), "{ids:?}");
        assert!(ids.contains(&"live-0000".to_string()));
        let text = wire(&out);
        assert!(!text.contains("admin-portal") && !text.contains("referral-monitor"));
        assert!(text.len() < PRIMARY_PUBLISH_CAP);
    }

    #[test]
    fn a_work_satellites_big_queue_is_still_published_as_metadata_within_the_cap() {
        let mut f = forwarder(Egress::Work);
        let out = f
            .publish(heavy_msg(heavy_queue(340)))
            .expect("a metadata job list is published");
        assert!(wire(&out).len() < PRIMARY_PUBLISH_CAP);
        assert!(!wire(&out).contains("Reviewed the diff"));
        // A work host publishes pseudonymous refs and no times, so no job can be
        // shown to be old: none is dropped, they are reduced instead.
        let ids: HashSet<String> = job_ids_of(&out).into_iter().collect();
        assert_eq!(ids.len(), 400, "every job is still listed");
        let record = SatelliteRecord {
            name: "kobe".into(),
            egress: Egress::Work,
        };
        assert!(ingest_from_satellite(&record, out, &SensitiveTags::default()).is_ok());
    }

    #[test]
    fn a_queue_that_cannot_fit_even_minimised_is_logged_as_an_error_once_and_keeps_every_live_job()
    {
        let (logs, _guard) = capture_logs();
        let queue: Vec<_> = (0..1500)
            .map(|i| heavy_job(&format!("live-{i:04}"), "running", "/code/blog", 70))
            .collect();
        let mut f = forwarder(Egress::Personal);
        let first = f.publish(heavy_msg(queue.clone()));
        f.publish(heavy_msg(queue.clone()));
        f.republish(heavy_msg(queue));
        let errors: Vec<String> = logs
            .text()
            .lines()
            .filter(|l| l.contains("ERROR"))
            .map(str::to_string)
            .collect();
        assert_eq!(errors.len(), 1, "{errors:#?}");
        assert!(!errors[0].contains("live-") && !errors[0].contains("/code/blog"));
        let out = first.expect("a queue over the cap is still published");
        assert_eq!(
            job_ids_of(&out).len(),
            1500,
            "a running job is never dropped"
        );
    }

    #[test]
    fn a_frame_is_weighed_at_its_length_on_the_wire() {
        let msg = ServerMsg::MotherJobs {
            jobs: heavy_queue(20),
            host: Some("sat".into()),
        };
        assert_eq!(publish_frame_len(&msg), wire(&msg).len());
    }
}
