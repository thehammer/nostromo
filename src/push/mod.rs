//! Push notifications (W13): a closed-vocabulary push engine on the primary.
//!
//! The engine watches everything the primary sees (its own frames and every
//! satellite's), derives what is waiting on the operator ([`items`]), decides
//! when each device is told ([`schedule`], a pure state machine), renders the
//! text from a closed vocabulary ([`vocab`]) and sends it straight to Apple
//! ([`apns`], through [`transport`]). Satellites send nothing to Apple.
//!
//! No text a worker, an agent, a person or GitHub wrote ever reaches a
//! notification: see [`vocab`] and [`items`].

pub mod admin;
pub mod apns;
pub mod apns_jwt;
pub mod apns_key;
pub mod cli;
pub mod detail;
pub mod devices;
pub mod items;
pub mod owner;
pub mod publisher;
pub mod schedule;
pub mod sent_log;
pub mod transport;
pub mod vocab;
pub mod voice;
pub mod wire;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use tokio::sync::{broadcast, mpsc};
use tracing::{debug, info, warn};

use crate::config::PushConfig;
use crate::data::perri_queue::PrQueueItem;
use crate::ipc::act::decide::{device_may_answer_decision, DecisionFacts as AnswerFacts};
use crate::ipc::devices::{DeviceKind, DeviceRegistry, DeviceStanding};
use crate::ipc::peer::{PeerTrust, SensitiveTags};
use crate::ipc::protocol::{ClientMsg, DecisionResolution, ServerMsg};
use crate::mother::MotherJob;
use detail::{Capture, ItemText};
use devices::{sanitize_prefs, valid_apns_token, DeviceStore, PushDevice};
use items::{
    approval_item, decision_item, job_waits, mother_items, review_items, ApprovalFacts,
    DecisionFacts, Detail, ItemKey, Waiting,
};
use publisher::{Delivery, InterruptionLevel, PushType, RelayData, RelayRequest};
use schedule::{enabled_waiting, DeviceSchedule, Effect, ScheduleCfg};
use sent_log::{SentLine, SentLog};
use transport::PushTransport;
use vocab::{render_alert, render_summary, render_withdrawal, RenderContext, Rendered};
pub use voice::{mother_reason_code, VoiceWaiting, VoiceWaitingItem};
use wire::{
    HostClass, PushCapabilities, PushEnded, PushEndedHow, PushEnvironment, PushKind, PushOutcome,
    PushPrefs, PushResultClass, PushStatusBody, PushWaitingItem,
};

/// Advertised in `Welcome.features` by a primary that runs the engine.
pub const FEATURE_PUSH: &str = "push";
/// Advertised by a primary that runs the engine: it answers `PushDetail` (W16).
pub const FEATURE_PUSH_DETAIL: &str = "push_detail";
/// Advertised by every daemon: it accepts `operator_presence` from the verified app.
pub const FEATURE_PRESENCE: &str = "presence";

/// An item with no expiry of its own is held by Apple for at most this long.
const DEFAULT_EXPIRY: ChronoDuration = ChronoDuration::hours(4);
/// A satellite that is not connected and has said nothing for this long is
/// forgotten: its items are no longer counted.
const HOST_FORGET_AFTER: ChronoDuration = ChronoDuration::minutes(10);
/// How often the retained-frame cache is compared with what the engine holds.
const RECONCILE_EVERY: ChronoDuration = ChronoDuration::seconds(30);
/// A ceiling on open decisions tracked per host, whatever a satellite sends. It
/// is per host so one satellite cannot crowd out another's, or the daemon's own;
/// past it the host's oldest decision is dropped to make room.
const MAX_DECISIONS_PER_HOST: usize = 64;
/// The same ceiling for sessions with approval requests held, per host.
const MAX_APPROVALS_PER_HOST: usize = 64;
/// An approval item first seen this soon after the engine first heard from its
/// host (a primary restart, or a satellite that just connected and replayed what
/// it holds) was already waiting: counted, never pushed (D8).
pub const APPROVAL_SEED_WINDOW: ChronoDuration = ChronoDuration::seconds(10);
/// An approval session keeps its collapse id this long after its item ended, so
/// a re-ask replaces its own notification in place instead of stacking.
const APPROVAL_REF_KEEP: ChronoDuration = ChronoDuration::minutes(10);
/// How long `push_detail` still says how an item ended.
const ENDING_KEEP: ChronoDuration = ChronoDuration::minutes(10);
/// A ceiling on remembered endings; past it the oldest is dropped.
const MAX_ENDINGS: usize = 256;
/// A device's open connections are sent a changed `push_waiting` at most this often.
const LIVE_MIN_GAP: ChronoDuration = ChronoDuration::seconds(1);

/// Where the engine sends a frame to every open connection of one device
/// (the device hub's `send_to_device`). Unset: no live updates.
pub type DeviceSink = Arc<dyn Fn(&str, ServerMsg) + Send + Sync>;
/// Who may be told about a satellite session's held approval requests (device
/// approvals slice 2): the router's own card rule, asked by the engine.
pub trait ApprovalEligibility: Send + Sync {
    /// The device holds Act now and `host`'s last report accepts it.
    fn may_answer(&self, host: &str, device_id: &str) -> bool;
    /// The device has a live routed attach to `tag` on `host` that asked for
    /// approval cards.
    fn attached_with_cards(&self, device_id: &str, host: &str, tag: &str) -> bool;
    /// `host` publishes `tag` under its real name right now (not held from
    /// devices by its Mac): the router delivers a card only then. A session
    /// kept or marked while a request is held stops being published, and its
    /// count with it, so this is what stops it being pushed.
    fn session_shared(&self, _host: &str, _tag: &str) -> bool {
        true
    }
    /// `host` is connected and has reported what it accepts and what it
    /// publishes since it (re)connected. False while its uplink is down, or up
    /// but not yet settled: the other answers are then unknown, not no, and the
    /// engine keeps what it already told a device exactly as it is.
    fn host_settled(&self, _host: &str) -> bool {
        true
    }
}

/// What [`ApprovalEligibility`] said, asked once per plan without the state
/// lock held: `(host, device)` pairs that may answer, and `(device, host, tag)`
/// attaches with cards. Empty without an eligibility: nobody may answer.
#[derive(Default)]
struct Eligible {
    may: BTreeSet<(String, String)>,
    attached: BTreeSet<(String, String, String)>,
    /// `(host, tag)` sessions their host publishes now.
    shared: BTreeSet<(String, String)>,
    /// Hosts of held sessions that are not settled (see
    /// [`ApprovalEligibility::host_settled`]).
    unsettled: BTreeSet<String>,
    /// Devices that hold Act now, and what each is (from the registry).
    acts: BTreeSet<String>,
    kinds: BTreeMap<String, DeviceKind>,
}

impl Eligible {
    fn may_answer(&self, host: &str, device_id: &str) -> bool {
        self.may
            .contains(&(host.to_string(), device_id.to_string()))
    }

    fn attached(&self, device_id: &str, w: &Waiting) -> bool {
        match &w.key {
            ItemKey::Approval { host, tag } => {
                self.attached
                    .contains(&(device_id.to_string(), host.clone(), tag.clone()))
            }
            _ => false,
        }
    }

    /// Is `w` an approval item whose host is away (not settled)?
    fn away(&self, w: &Waiting) -> bool {
        matches!(&w.key, ItemKey::Approval { host, .. } if self.unsettled.contains(host))
    }

    /// May `device_id` be told the tag of `tag` on `host`: it may answer there
    /// and the host publishes the session.
    fn may_see_tag(&self, host: &str, tag: &str, device_id: &str) -> bool {
        self.may_answer(host, device_id)
            && self.shared.contains(&(host.to_string(), tag.to_string()))
    }

    /// May `device_id` answer the open decision `d` itself: the one D1 rule over
    /// the host's facts. On the primary holding Act is being accepted; on a
    /// satellite, `may` already says Act held and the host accepts.
    fn may_answer_decision(&self, d: &DecisionEntry, device_id: &str) -> bool {
        let Some(kind) = self.kinds.get(device_id).copied() else {
            return false;
        };
        let (holds, accepted) = if d.local {
            let holds = self.acts.contains(device_id);
            (holds, holds)
        } else {
            let may = self.may_answer(&d.host, device_id);
            (may, may)
        };
        device_may_answer_decision(d.answer, holds, accepted, kind)
    }

    /// May `device_id`, with `caps`, be told about `w` at all? Every item but an
    /// approval; an approval only to a build that decodes the kind and a device
    /// that may answer it. While its host is away the answer is unknown: an
    /// approval the device's schedule already tracks (`tracked`) stays, any
    /// other is not reachable yet.
    fn reachable(
        &self,
        w: &Waiting,
        caps: PushCapabilities,
        device_id: &str,
        tracked: bool,
    ) -> bool {
        match &w.key {
            ItemKey::Approval { host, tag } => {
                caps.approvals
                    && if self.away(w) {
                        tracked
                    } else {
                        self.may_see_tag(host, tag, device_id)
                    }
            }
            _ => true,
        }
    }

    /// Is `w` an approval `device_id` could answer on a host that is settled,
    /// but whose session the host does not publish? That is a sensitive focus
    /// (held from devices by its Mac), but also any session not published for
    /// another reason, such as sharing just turned off; counting it leaks
    /// nothing. The only reason [`Self::reachable`] refuses it that a voice
    /// answer may count (as a private item, never named).
    fn withheld_as_sensitive(&self, w: &Waiting, caps: PushCapabilities, device_id: &str) -> bool {
        match &w.key {
            ItemKey::Approval { host, tag } => {
                caps.approvals
                    && !self.away(w)
                    && self.may_answer(host, device_id)
                    && !self.shared.contains(&(host.clone(), tag.clone()))
            }
            _ => false,
        }
    }
}

/// What one device may be told about: the single per-device filter, so what is
/// pushed, what `push_waiting` lists and the badge always agree. The schedule
/// is given this list (it applies the kind switches itself); the badge, the
/// summaries and `push_waiting` count [`enabled_waiting`] of it.
fn device_waiting(
    waiting: &[Waiting],
    caps: PushCapabilities,
    device_id: &str,
    eligible: &Eligible,
    schedule: Option<&DeviceSchedule>,
) -> Vec<Waiting> {
    waiting
        .iter()
        .filter(|w| {
            let tracked = schedule.is_some_and(|s| s.tracks(&w.key));
            eligible.reachable(w, caps, device_id, tracked)
        })
        .cloned()
        .collect()
}

/// Whether the push engine took a client message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dispatched {
    Handled,
    NotHandled,
}

/// Where the engine reads its `[push]` table, on every render, so that
/// `nostromo push host` takes effect without a restart.
pub type ConfigSource = Arc<dyn Fn() -> PushConfig + Send + Sync>;
/// The retained frames the server holds, for the periodic reconcile.
pub type RetainedSource = Arc<dyn Fn() -> Vec<ServerMsg> + Send + Sync>;

struct DecisionEntry {
    host: String,
    facts: DecisionFacts,
    raised: DateTime<Utc>,
    /// The frame came from the daemon itself (the primary's own session).
    local: bool,
    /// The host's facts on whether devices may answer it.
    answer: AnswerFacts,
}

/// What a device was last given as its waiting list, and when.
struct Live {
    last: String,
    at: DateTime<Utc>,
}

struct ApprovalEntry {
    host: String,
    facts: ApprovalFacts,
    raised: DateTime<Utc>,
}

struct State {
    devices: DeviceStore,
    sent: SentLog,
    schedules: BTreeMap<String, DeviceSchedule>,
    // What the sources last said, derived on arrival.
    mother: BTreeMap<String, Vec<Waiting>>,
    reviews: BTreeMap<String, Vec<Waiting>>,
    decisions: BTreeMap<(String, String), DecisionEntry>,
    /// How items ended, by `item_ref`: the endings ring.
    endings: BTreeMap<String, PushEnded>,
    /// What each device was last given as its waiting list.
    live: BTreeMap<String, Live>,
    /// Satellite sessions with approval requests a device may answer, by
    /// `(host, tag)`. Never any text of a request.
    approvals: BTreeMap<(String, String), ApprovalEntry>,
    /// A session's request start while no device may answer it though it is
    /// still held: `(raised, since)`. Its return is the same request.
    withheld: BTreeMap<(String, String), (DateTime<Utc>, DateTime<Utc>)>,
    // What an item's notification may say on the phone (W16), by item: captured
    // with the frame, pruned with the item, and judged again on every request.
    texts: BTreeMap<ItemKey, ItemText>,
    // Bookkeeping that follows an item's life.
    first_seen: BTreeMap<ItemKey, DateTime<Utc>>,
    refs: BTreeMap<ItemKey, String>,
    /// When an approval item whose collapse id is still kept ended.
    ref_ended: BTreeMap<ItemKey, DateTime<Utc>>,
    preexisting: BTreeSet<ItemKey>,
    review_host: BTreeMap<(String, u64), String>,
    // Satellites.
    host_seen: BTreeMap<String, DateTime<Utc>>,
    /// When the engine first heard from each host (since it was last forgotten).
    host_since: BTreeMap<String, DateTime<Utc>>,
    connected: BTreeSet<String>,
    seeded_mother: BTreeSet<String>,
    seeded_reviews: BTreeSet<String>,
    /// Hosts whose latest queue frame is not a working fetch.
    stale_reviews: BTreeSet<String>,
    resync: bool,
    last_reconcile: DateTime<Utc>,
    last_prune: DateTime<Utc>,
}

/// One notification to send, with what to log about it.
struct Outgoing {
    push_id: String,
    request: RelayRequest,
    /// `(kind, host, title, body, outcome when Apple accepts)`; `None` for a
    /// badge-only push, which is not a notification and is not listed.
    log: Option<(String, String, String, String, PushOutcome)>,
}

pub struct PushEngine {
    config: ConfigSource,
    transport: Arc<dyn PushTransport>,
    /// What `push status` names about the sender: never the key itself.
    info: SenderInfo,
    registry: Option<Arc<DeviceRegistry>>,
    local_host: String,
    /// The daemon's sensitive-tag registry, for `PushDetail` (W16). Empty until set.
    sensitive: Mutex<SensitiveTags>,
    /// Who may answer an approval (device approvals slice 2). Unset: nobody.
    eligibility: Mutex<Option<Arc<dyn ApprovalEligibility>>>,
    /// Where a changed `push_waiting` is sent to a device's open connections.
    sink: Mutex<Option<DeviceSink>>,
    state: Mutex<State>,
    /// Serialises sends, so a notification and its replacement reach Apple
    /// in the order they were decided.
    gate: tokio::sync::Mutex<()>,
    /// When each device was last sent a test (`nostromo push test`).
    last_test: Mutex<BTreeMap<String, DateTime<Utc>>>,
}

/// What the sender is signed in as, for `push status`: the Key ID only as its
/// fingerprint.
#[derive(Debug, Clone, Default)]
pub struct SenderInfo {
    pub key_id_fp: String,
    pub team_id: String,
    pub topic: String,
}

/// Why the engine is not running. The words are what `push status` shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOff {
    /// `[push] enabled = false`.
    Disabled,
    /// No `[push.apns]` (and no `relay_url`).
    NotConfigured,
    /// No `[push.apns]`, but the removed `relay_url` is set.
    RelayRemoved,
    Key(apns_key::KeyProblem),
}

impl PushOff {
    /// The word on the wire and in `push status`.
    pub fn word(self) -> String {
        match self {
            Self::Disabled => "disabled".to_string(),
            Self::NotConfigured => "not_configured".to_string(),
            Self::RelayRemoved => "relay_removed".to_string(),
            Self::Key(p) => serde_json::to_value(p)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default(),
        }
    }

    /// The one fixed line logged at start; none for a plain off switch or an
    /// unconfigured table, which are not problems.
    pub fn line(self) -> Option<&'static str> {
        match self {
            Self::Disabled | Self::NotConfigured => None,
            Self::RelayRemoved => Some("push: relay mode was removed; configure [push.apns]"),
            Self::Key(p) => Some(p.line()),
        }
    }
}

/// Logged once when both the removed `relay_url` and `[push.apns]` are set.
pub const RELAY_URL_IGNORED_LINE: &str = "push: relay_url is ignored; sending direct to Apple";

impl PushEngine {
    /// The engine, or `None` (with its one line logged) when it cannot run.
    pub fn new(
        config: ConfigSource,
        local_host: String,
        registry: Option<Arc<DeviceRegistry>>,
    ) -> Option<Arc<Self>> {
        match Self::start(config, local_host, registry) {
            Ok(engine) => Some(engine),
            Err(off) => {
                if let Some(line) = off.line() {
                    warn!("{line}");
                }
                None
            }
        }
    }

    /// Build the engine from `[push]` and `[push.apns]`: validate the config,
    /// load the key and make the sender for Apple's two hosts.
    pub fn start(
        config: ConfigSource,
        local_host: String,
        registry: Option<Arc<DeviceRegistry>>,
    ) -> Result<Arc<Self>, PushOff> {
        let cfg = config();
        if !cfg.enabled {
            return Err(PushOff::Disabled);
        }
        let has_relay = cfg
            .relay_url
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty());
        let resolved = match cfg.resolved_apns() {
            None if has_relay => return Err(PushOff::RelayRemoved),
            None => return Err(PushOff::NotConfigured),
            Some(r) => r.map_err(PushOff::Key)?,
        };
        let key = apns_key::load_key(&resolved.key_path, apns_key::current_euid())
            .map_err(PushOff::Key)?
            .with_ids(&resolved.key_id, &resolved.team_id);
        let sender = apns::ApnsSender::new(
            key,
            resolved.topic.clone(),
            apns::ApnsEndpoints::apple(),
            Arc::new(apns_jwt::SystemClock),
            Arc::new(apns::RandomJitter),
        )
        .map_err(|_| PushOff::Key(apns_key::KeyProblem::ConfigIncomplete))?;
        if has_relay {
            warn!("{RELAY_URL_IGNORED_LINE}");
        }
        let info = SenderInfo {
            key_id_fp: apns_key::key_id_fingerprint(&resolved.key_id),
            team_id: resolved.team_id,
            topic: resolved.topic,
        };
        Ok(Self::build(
            config,
            local_host,
            registry,
            Arc::new(sender),
            info,
        ))
    }

    /// An engine over any transport: the loopback fake or a recording one. `None`
    /// when `[push]` is disabled.
    #[cfg(feature = "test-support")]
    pub fn with_sender(
        config: ConfigSource,
        local_host: String,
        registry: Option<Arc<DeviceRegistry>>,
        transport: Arc<dyn PushTransport>,
        info: SenderInfo,
    ) -> Option<Arc<Self>> {
        if !config().enabled {
            return None;
        }
        Some(Self::build(config, local_host, registry, transport, info))
    }

    fn build(
        config: ConfigSource,
        local_host: String,
        registry: Option<Arc<DeviceRegistry>>,
        transport: Arc<dyn PushTransport>,
        info: SenderInfo,
    ) -> Arc<Self> {
        let cfg = config();
        let home = dirs_next::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let state_dir = cfg
            .state_dir
            .clone()
            .unwrap_or_else(|| home.join(".nostromo").join("push"));
        let now = Utc::now();
        Arc::new(Self {
            transport,
            info,
            config,
            registry,
            local_host,
            sensitive: Mutex::new(SensitiveTags::in_memory()),
            eligibility: Mutex::new(None),
            sink: Mutex::new(None),
            state: Mutex::new(State {
                devices: DeviceStore::load(state_dir.join("devices.json")),
                sent: SentLog::load(state_dir.join("sent.jsonl"), now),
                schedules: BTreeMap::new(),
                mother: BTreeMap::new(),
                reviews: BTreeMap::new(),
                decisions: BTreeMap::new(),
                endings: BTreeMap::new(),
                live: BTreeMap::new(),
                approvals: BTreeMap::new(),
                withheld: BTreeMap::new(),
                texts: BTreeMap::new(),
                first_seen: BTreeMap::new(),
                refs: BTreeMap::new(),
                ref_ended: BTreeMap::new(),
                preexisting: BTreeSet::new(),
                review_host: BTreeMap::new(),
                host_seen: BTreeMap::new(),
                host_since: BTreeMap::new(),
                connected: BTreeSet::new(),
                seeded_mother: BTreeSet::new(),
                seeded_reviews: BTreeSet::new(),
                stale_reviews: BTreeSet::new(),
                resync: false,
                last_reconcile: now,
                last_prune: now,
            }),
            gate: tokio::sync::Mutex::new(()),
            last_test: Mutex::new(BTreeMap::new()),
        })
    }

    /// Use the daemon's sensitive-tag registry when deciding whether an item's
    /// text may be shown on the phone (W16). Without it nothing is sensitive.
    pub fn set_sensitive_tags(&self, tags: SensitiveTags) {
        *self.sensitive.lock().unwrap() = tags;
    }

    /// Use the router's card rule to decide which device may be told about an
    /// approval (device approvals slice 2). Without it no device is.
    pub fn set_approval_eligibility(&self, eligibility: Arc<dyn ApprovalEligibility>) {
        *self.eligibility.lock().unwrap() = Some(eligibility);
    }

    /// Ask the eligibility about every registered device and every held
    /// approval session, with no engine lock held while it answers.
    fn eligible_now(&self) -> Eligible {
        self.eligible_now_with(None)
    }

    /// [`Self::eligible_now`], also asked about `extra`: a device with no push
    /// registration (a watch) that is still told a waiting list.
    fn eligible_now_with(&self, extra: Option<&str>) -> Eligible {
        let (devices, sessions, decision_hosts) = {
            let st = self.state.lock().unwrap();
            let sessions: Vec<(String, String)> = st.approvals.keys().cloned().collect();
            let decision_hosts: BTreeSet<String> = st
                .decisions
                .values()
                .filter(|d| !d.local)
                .map(|d| d.host.clone())
                .collect();
            let mut devices = st.devices.ids();
            if let Some(extra) = extra {
                if !devices.iter().any(|d| d == extra) {
                    devices.push(extra.to_string());
                }
            }
            (devices, sessions, decision_hosts)
        };
        let mut out = Eligible::default();
        if let Some(registry) = &self.registry {
            for device in &devices {
                if let Some(kind) = registry.kind_of(device) {
                    out.kinds.insert(device.clone(), kind);
                }
                if registry.act_key(device).is_some() {
                    out.acts.insert(device.clone());
                }
            }
        }
        let Some(eligibility) = self.eligibility.lock().unwrap().clone() else {
            return out;
        };
        let approval_hosts: BTreeSet<&String> = sessions.iter().map(|(h, _)| h).collect();
        // Decision hosts are deliberately not in the unsettled-host loop below: a
        // decision is never held back while its host is away (only an approval is).
        let mut hosts = approval_hosts.clone();
        hosts.extend(decision_hosts.iter());
        for host in &approval_hosts {
            if !eligibility.host_settled(host) {
                out.unsettled.insert((*host).clone());
            }
        }
        for (host, tag) in &sessions {
            if eligibility.session_shared(host, tag) {
                out.shared.insert((host.clone(), tag.clone()));
            }
        }
        for device in &devices {
            for host in &hosts {
                if eligibility.may_answer(host, device) {
                    out.may.insert(((*host).clone(), device.clone()));
                }
            }
            for (host, tag) in &sessions {
                if eligibility.attached_with_cards(device, host, tag) {
                    out.attached
                        .insert((device.clone(), host.clone(), tag.clone()));
                }
            }
        }
        out
    }

    /// Run the engine: watch the broadcast channel, and step every device's
    /// schedule on each relevant frame and once a second.
    pub fn spawn(
        self: &Arc<Self>,
        mut rx: broadcast::Receiver<ServerMsg>,
        retained: Option<RetainedSource>,
    ) -> tokio::task::JoinHandle<()> {
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            info!("push engine started");
            loop {
                let mut dirty = false;
                tokio::select! {
                    received = rx.recv() => match received {
                        Ok(msg) => dirty = engine.ingest(msg, Utc::now()),
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            warn!("push engine lagged {n} broadcast messages; it will reconcile");
                            engine.state.lock().unwrap().resync = true;
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                    _ = tick.tick() => {
                        engine.housekeeping(retained.as_ref(), Utc::now());
                        dirty = true;
                    }
                }
                if dirty {
                    engine.run(Utc::now());
                }
            }
        })
    }

    // ── the paired phone's verbs ─────────────────────────────────────────────

    /// A paired phone's push verbs, scoped to its own device record. Handled only
    /// for `(Paired, Some(device_id))`; every other peer gets `NotHandled` and
    /// falls through to the refusal (the verbs are not network verbs).
    pub fn dispatch(
        &self,
        msg: &ClientMsg,
        trust: PeerTrust,
        ws_device: Option<&str>,
        reply: &mpsc::UnboundedSender<ServerMsg>,
    ) -> Dispatched {
        let (PeerTrust::Paired, Some(device_id)) = (trust, ws_device) else {
            return Dispatched::NotHandled;
        };
        let now = Utc::now();
        match msg {
            ClientMsg::RegisterPush {
                apns_token,
                environment,
                tz,
                capabilities,
            } => {
                self.register(device_id, apns_token, *environment, tz, *capabilities);
                let _ = reply.send(self.status_for(device_id));
            }
            ClientMsg::SetPushPrefs { prefs } => {
                self.set_prefs(device_id, prefs.clone());
                let _ = reply.send(self.status_for(device_id));
            }
            ClientMsg::PushSentLog => {
                let st = self.state.lock().unwrap();
                let entries = st
                    .devices
                    .get(device_id)
                    .map(|d| st.sent.entries_for(&d.push_id, now))
                    .unwrap_or_default();
                let _ = reply.send(ServerMsg::PushSentLog { entries });
            }
            ClientMsg::PushWaiting => {
                let _ = reply.send(self.waiting_for(device_id, now));
            }
            ClientMsg::PushDetail { item_ref } => {
                let _ = reply.send(self.detail_for(device_id, item_ref, now));
            }
            _ => return Dispatched::NotHandled,
        }
        Dispatched::Handled
    }

    fn register(
        &self,
        device_id: &str,
        apns_token: &str,
        environment: PushEnvironment,
        tz: &str,
        capabilities: PushCapabilities,
    ) {
        if !valid_apns_token(apns_token) {
            warn!("push registration refused: not an APNs token");
            return;
        }
        let mut st = self.state.lock().unwrap();
        if let Err(e) = st
            .devices
            .register(device_id, apns_token, environment, tz, capabilities)
        {
            warn!("push registration not saved: {e:#}");
        }
    }

    fn set_prefs(&self, device_id: &str, prefs: PushPrefs) {
        let Some(prefs) = sanitize_prefs(prefs) else {
            warn!("push settings refused: not valid");
            return;
        };
        let mut st = self.state.lock().unwrap();
        if let Err(e) = st.devices.set_prefs(device_id, prefs) {
            warn!("push settings not saved: {e:#}");
        }
    }

    fn status_for(&self, device_id: &str) -> ServerMsg {
        let cfg = (self.config)();
        let st = self.state.lock().unwrap();
        let (prefs, status) = match st.devices.get(device_id) {
            Some(d) => (d.prefs.clone(), st.sent.status(&d.push_id)),
            None => (PushPrefs::default(), Default::default()),
        };
        ServerMsg::PushStatus(PushStatusBody {
            prefs,
            host_classes: cfg.hosts.clone(),
            work_owners: cfg.resolved_work_owners(),
            last_ok_at: status.last_ok_at,
            failing_since: status.failing_since,
            review_queue_unfetched: self.hosts_without_a_review_queue(&st),
            registrations_refused: st.devices.unreadable_file().is_some(),
        })
    }

    /// The daemon's own host and every satellite heard from, minus those whose
    /// review queue has arrived at least once since start (a frame built
    /// before any fetch landed, `queue_unfetched`, does not count).
    fn hosts_without_a_review_queue(&self, st: &State) -> Vec<String> {
        let mut hosts: BTreeSet<&String> = st.host_seen.keys().collect();
        hosts.insert(&self.local_host);
        hosts
            .into_iter()
            .filter(|h| !st.seeded_reviews.contains(*h))
            .cloned()
            .collect()
    }

    /// Which repository names a shared surface may show, from the current config.
    pub fn repo_rule(&self) -> crate::ipc::glance::RepoRule {
        crate::ipc::glance::RepoRule::from_config(&(self.config)())
    }

    /// The primary's own host label, as its items carry it.
    pub fn local_host(&self) -> &str {
        &self.local_host
    }

    /// What `PushWaiting` answers `device_id` at `now`.
    pub fn waiting_at(&self, device_id: &str, now: DateTime<Utc>) -> ServerMsg {
        self.waiting_for(device_id, now)
    }

    /// What `PushDetail` answers `device_id` at `now`.
    pub fn detail_at(&self, device_id: &str, item_ref: &str, now: DateTime<Utc>) -> ServerMsg {
        self.detail_for(device_id, item_ref, now)
    }

    /// `push_waiting` for a **watch**, which has no push registration: the same
    /// single filter as a phone's, with the watch's own id for every sharing
    /// and eligibility check, approvals always eligible by capability, and the
    /// kind switches of its `companion` phone when that phone has a push
    /// record, else a fresh registration's defaults. Read-only: nothing is put in the live map or the sent log.
    pub fn waiting_for_watch(
        &self,
        watch_id: &str,
        companion: Option<&str>,
        now: DateTime<Utc>,
    ) -> ServerMsg {
        let eligible = self.eligible_now_with(Some(watch_id));
        let mut st = self.state.lock().unwrap();
        let waiting = self.waiting(&mut st, now);
        let prefs = companion
            .and_then(|c| st.devices.get(c))
            .map(|d| d.prefs.clone())
            .unwrap_or_default();
        // The companion's tracked-items schedule is deliberately not used: it
        // records what *that phone* was told while a host is away, which is no
        // evidence about what this watch may see. While a host is unsettled the
        // watch is told no approval from it (never more than it may see).
        let caps = PushCapabilities {
            approvals: true,
            ..Default::default()
        };
        waiting_msg_with(&st, &waiting, watch_id, &eligible, now, &prefs, caps, None)
    }

    /// What a **voice** answer for `device_id` is built from: the device's own
    /// waiting list, filtered exactly as `push_waiting` is (its own
    /// capabilities, kind switches and schedule) and the badge that list gives,
    /// reduced to the closed facts a spoken summary may use. Read-only: nothing
    /// is put in the live map or the sent log (never use [`Self::waiting_at`]
    /// for this: it records the live map).
    pub fn voice_waiting(&self, device_id: &str, now: DateTime<Utc>) -> VoiceWaiting {
        let eligible = self.eligible_now_with(Some(device_id));
        let mut st = self.state.lock().unwrap();
        let waiting = self.waiting(&mut st, now);
        let (prefs, caps) = st
            .devices
            .get(device_id)
            .map(|d| (d.prefs.clone(), d.capabilities))
            .unwrap_or_default();
        let schedule = st.schedules.get(device_id);
        let enabled = device_enabled(&waiting, device_id, &eligible, now, &prefs, caps, schedule);
        let withheld: Vec<Waiting> = waiting
            .iter()
            .filter(|w| eligible.withheld_as_sensitive(w, caps, device_id))
            .cloned()
            .collect();
        let withheld_sensitive_approvals = enabled_waiting(&withheld, &prefs, now).len();
        let sensitive = self.sensitive.lock().unwrap().clone();
        let items = enabled
            .iter()
            .map(|w| {
                let mut item = VoiceWaitingItem::of(w);
                item.sensitive = match &w.key {
                    ItemKey::Decision { .. } => st
                        .texts
                        .get(&w.key)
                        .and_then(|t| t.tag())
                        .is_some_and(|tag| sensitive.tag_is_sensitive(tag)),
                    ItemKey::Approval { tag, .. } => sensitive.tag_is_sensitive(tag),
                    ItemKey::Mother { job_id, .. } | ItemKey::Attention { job_id, .. } => {
                        sensitive.job_is_sensitive(job_id)
                    }
                    ItemKey::Review { .. } => false,
                };
                item
            })
            .collect();
        let reviews_current =
            self.hosts_without_a_review_queue(&st).is_empty() && st.stale_reviews.is_empty();
        VoiceWaiting {
            badge: enabled.len() as u32,
            items,
            withheld_sensitive_approvals,
            reviews_current,
        }
    }

    fn waiting_for(&self, device_id: &str, now: DateTime<Utc>) -> ServerMsg {
        let eligible = self.eligible_now();
        let mut st = self.state.lock().unwrap();
        let waiting = self.waiting(&mut st, now);
        let msg = waiting_msg(&st, &waiting, device_id, &eligible, now);
        // What the device was just given is what a later change is measured from.
        if let Some(last) = live_key(&msg) {
            st.live
                .insert(device_id.to_string(), Live { last, at: now });
        }
        msg
    }

    /// The answer to `PushDetail` from `device_id`: whether the item still waits
    /// and, only when [`detail::text_for`] allows it, its first line. For an
    /// approval item, never text, and its session's tag only to a device that
    /// may answer it. An item that ended within [`ENDING_KEEP`] says how. The
    /// config is read, and the eligibility asked, with no state lock held.
    fn detail_for(&self, device_id: &str, item_ref: &str, now: DateTime<Utc>) -> ServerMsg {
        let cfg = (self.config)();
        let sensitive = self.sensitive.lock().unwrap().clone();
        let eligible = self.eligible_now();
        let mut st = self.state.lock().unwrap();
        let caps = st
            .devices
            .get(device_id)
            .map(|d| d.capabilities)
            .unwrap_or_default();
        let waiting = self.waiting(&mut st, now);
        let schedule = st.schedules.get(device_id);
        // The same per-device filter as `push_waiting`: an item this device
        // may not be told about answers like a stale reference.
        let reachable = device_waiting(&waiting, caps, device_id, &eligible, schedule);
        if let Some(w) = reachable.iter().find(|w| w.item_ref == item_ref) {
            let facts = item_facts(&st, w, device_id, &eligible);
            return ServerMsg::PushDetail {
                item_ref: w.item_ref.clone(),
                waiting: true,
                text: detail::text_for(w, st.texts.get(&w.key), &cfg, &sensitive),
                host: Some(vocab::host_label(&w.host).to_string()),
                tag: facts.tag,
                may_answer: facts.may_answer,
                request_id: facts.request_id,
                ended: None,
            };
        }
        prune_endings(&mut st, now);
        let mut ended = st.endings.get(item_ref).cloned();
        // An approval that ended is told only to a device that could still answer
        // on its host, like the waiting branch above: who closed it, and where, is
        // the same fact it would not be given while the item waited.
        let approval_host = ended.as_ref().and_then(|_| {
            st.refs.iter().find_map(|(key, r)| match key {
                ItemKey::Approval { host, .. } if r == item_ref => Some(host.clone()),
                _ => None,
            })
        });
        drop(st);
        if let Some(host) = approval_host {
            let eligibility = self.eligibility.lock().unwrap().clone();
            if !(caps.approvals && eligibility.is_some_and(|e| e.may_answer(&host, device_id))) {
                ended = None;
            }
        }
        ServerMsg::PushDetail {
            item_ref: item_ref
                .chars()
                .take(detail::MAX_ITEM_REF_CHARS)
                .collect::<String>(),
            waiting: false,
            text: None,
            host: None,
            tag: None,
            may_answer: false,
            request_id: None,
            ended,
        }
    }

    // ── live updates ─────────────────────────────────────────────────────────

    /// Where to send a device's open connections a changed `PushWaiting`.
    pub fn set_device_sink(&self, sink: DeviceSink) {
        *self.sink.lock().unwrap() = Some(sink);
    }

    /// The waiting list of every device whose list or badge changed since it was
    /// last given one, at most one a second per device. A device with no list
    /// yet is only baselined: the phone asks on connect.
    fn live_updates(
        &self,
        st: &mut State,
        now: DateTime<Utc>,
        eligible: &Eligible,
    ) -> Vec<(String, ServerMsg)> {
        let waiting = self.waiting(st, now);
        let mut out = Vec::new();
        for id in st.devices.ids() {
            let msg = waiting_msg(st, &waiting, &id, eligible, now);
            let Some(key) = live_key(&msg) else { continue };
            match st.live.get(&id) {
                None => {
                    st.live.insert(id, Live { last: key, at: now });
                }
                Some(live) if live.last == key => {}
                Some(live) if now - live.at < LIVE_MIN_GAP => {}
                Some(_) => {
                    st.live.insert(id.clone(), Live { last: key, at: now });
                    out.push((id, msg));
                }
            }
        }
        let known: BTreeSet<String> = st.devices.ids().into_iter().collect();
        st.live.retain(|id, _| known.contains(id));
        out
    }

    fn send_live(&self, updates: Vec<(String, ServerMsg)>) {
        if updates.is_empty() {
            return;
        }
        let Some(sink) = self.sink.lock().unwrap().clone() else {
            return;
        };
        for (id, msg) in updates {
            sink(&id, msg);
        }
    }

    // ── sources ──────────────────────────────────────────────────────────────

    fn label(&self, host: Option<String>) -> String {
        host.unwrap_or_else(|| self.local_host.clone())
    }

    /// Fold one broadcast frame into the sources. True if the waiting set may
    /// have changed.
    pub fn ingest(&self, msg: ServerMsg, now: DateTime<Utc>) -> bool {
        if !matches!(
            msg,
            ServerMsg::MotherJobs { .. }
                | ServerMsg::PerriState { .. }
                | ServerMsg::DecisionRequest { .. }
                | ServerMsg::DecisionResolved { .. }
                | ServerMsg::ApprovalPending { host: Some(_), .. }
                | ServerMsg::Hosts { .. }
        ) {
            return false;
        }
        let mut st = self.state.lock().unwrap();
        match msg {
            ServerMsg::MotherJobs { jobs, host } => {
                let host = self.label(host);
                self.put_mother(&mut st, &host, mother_items(&host, &jobs), now);
                put_mother_texts(&mut st, &host, &jobs);
                true
            }
            // A frame built before any queue fetch landed says nothing: its empty
            // queue is unknown, not empty. Seeding from it would make every
            // requested review look new once the first real snapshot lands.
            // It does say that a queue read earlier is no longer current (that
            // daemon restarted).
            ServerMsg::PerriState {
                queue_unfetched: true,
                host,
                ..
            } => {
                let host = self.label(host);
                note_review_freshness(&mut st, &host, false);
                false
            }
            ServerMsg::PerriState {
                queue,
                queue_hidden,
                queue_stale,
                host,
                ..
            } => {
                let host = self.label(host);
                note_review_freshness(&mut st, &host, !queue_stale);
                // Visible and hidden rows together: a row moving between
                // groups never creates or withdraws a push.
                let rows = review_rows(&queue, &queue_hidden);
                self.put_reviews(&mut st, &host, review_items(&host, &rows), now);
                put_review_texts(&mut st, &host, &rows);
                true
            }
            ServerMsg::DecisionRequest {
                tag,
                prompt,
                request_id,
                choices,
                host,
                deadline,
                agent_class,
                operator_presence,
                repo,
                repo_owner,
                devices_may_answer,
                stays_on_host,
                ..
            } => {
                let local = host.is_none();
                let host = self.label(host);
                let key = (host.clone(), request_id.clone());
                if !st.decisions.contains_key(&key) {
                    let mut mine: Vec<_> = st
                        .decisions
                        .iter()
                        .filter(|((h, _), _)| *h == host)
                        .map(|(k, d)| (d.raised, k.clone()))
                        .collect();
                    if mine.len() >= MAX_DECISIONS_PER_HOST {
                        mine.sort();
                        let evict = mine.len() + 1 - MAX_DECISIONS_PER_HOST;
                        for (_, k) in mine.into_iter().take(evict) {
                            st.decisions.remove(&k);
                            st.texts.remove(&ItemKey::Decision {
                                host: k.0,
                                request_id: k.1,
                            });
                        }
                    }
                }
                st.texts.insert(
                    ItemKey::Decision {
                        host: host.clone(),
                        request_id: request_id.clone(),
                    },
                    Capture::decision(&tag, repo.as_deref(), &prompt),
                );
                heard_from(&mut st, &host, now);
                let raised = st.decisions.get(&key).map_or(now, |d| d.raised);
                st.decisions.insert(
                    key,
                    DecisionEntry {
                        host,
                        facts: DecisionFacts {
                            request_id,
                            choices: choices.len(),
                            deadline,
                            agent: agent_class,
                            presence: operator_presence,
                            repo,
                            owner: repo_owner,
                        },
                        raised,
                        local,
                        answer: AnswerFacts {
                            may_answer: devices_may_answer,
                            stays_on_host,
                        },
                    },
                );
                true
            }
            ServerMsg::DecisionResolved {
                request_id,
                host,
                resolution,
                by_device,
                ..
            } => {
                let host = self.label(host);
                let item = ItemKey::Decision {
                    host: host.clone(),
                    request_id: request_id.clone(),
                };
                st.texts.remove(&item);
                let (how, by_host) = match resolution {
                    DecisionResolution::Answered => (PushEndedHow::Answered, true),
                    DecisionResolution::Dismissed => (PushEndedHow::Dismissed, true),
                    DecisionResolution::Timeout => (PushEndedHow::TimedOut, false),
                    DecisionResolution::Cancelled => (PushEndedHow::Cancelled, false),
                };
                // The one free-text field of an ending: the primary's own decisions
                // reach here unchecked, so cap it the way a satellite's is.
                let by_device = by_device
                    .as_deref()
                    .and_then(crate::ipc::router::redact_by_device);
                let by_host =
                    (by_host && by_device.is_none()).then(|| vocab::host_label(&host).to_string());
                let ended = PushEnded {
                    how,
                    by_device,
                    by_host,
                    at: now,
                };
                record_ending(&mut st, &item, ended);
                st.decisions.remove(&(host, request_id)).is_some()
            }
            ServerMsg::ApprovalPending { .. } => put_approval(&mut st, msg, now),
            ServerMsg::Hosts { hosts } => {
                st.connected = hosts.iter().map(|h| h.name.clone()).collect();
                for h in &hosts {
                    heard_from(&mut st, &h.name, now);
                }
                false
            }
            _ => false,
        }
    }

    fn put_mother(&self, st: &mut State, host: &str, items: Vec<Waiting>, now: DateTime<Utc>) {
        heard_from(st, host, now);
        // The first snapshot of a host is what was already waiting.
        if st.seeded_mother.insert(host.to_string()) {
            st.preexisting.extend(items.iter().map(|w| w.key.clone()));
        }
        st.mother.insert(host.to_string(), items);
    }

    fn put_reviews(&self, st: &mut State, host: &str, items: Vec<Waiting>, now: DateTime<Utc>) {
        heard_from(st, host, now);
        if st.seeded_reviews.insert(host.to_string()) {
            st.preexisting.extend(items.iter().map(|w| w.key.clone()));
        }
        st.reviews.insert(host.to_string(), items);
    }

    /// Once a second: forget satellites that are gone, prune the sent log, and
    /// repair what a lagged receiver may have missed from the retained frames.
    pub fn housekeeping(&self, retained: Option<&RetainedSource>, now: DateTime<Utc>) {
        let snapshot = {
            let st = self.state.lock().unwrap();
            let due = st.resync || now - st.last_reconcile >= RECONCILE_EVERY;
            due.then(|| retained.map(|r| r())).flatten()
        };
        let mut st = self.state.lock().unwrap();
        if now - st.last_reconcile >= RECONCILE_EVERY || st.resync {
            let overwrite = std::mem::take(&mut st.resync);
            st.last_reconcile = now;
            for frame in snapshot.into_iter().flatten() {
                match frame {
                    ServerMsg::MotherJobs {
                        jobs,
                        host: Some(host),
                    } if overwrite || !st.mother.contains_key(&host) => {
                        self.put_mother(&mut st, &host, mother_items(&host, &jobs), now);
                        put_mother_texts(&mut st, &host, &jobs);
                    }
                    ServerMsg::PerriState {
                        queue,
                        queue_hidden,
                        host: Some(host),
                        queue_unfetched: false,
                        queue_stale,
                        ..
                    } if overwrite || !st.reviews.contains_key(&host) => {
                        note_review_freshness(&mut st, &host, !queue_stale);
                        let rows = review_rows(&queue, &queue_hidden);
                        self.put_reviews(&mut st, &host, review_items(&host, &rows), now);
                        put_review_texts(&mut st, &host, &rows);
                    }
                    ServerMsg::PerriState {
                        host: Some(host),
                        queue_unfetched: true,
                        ..
                    } if overwrite => note_review_freshness(&mut st, &host, false),
                    // What a lagged receiver may have missed of a session's
                    // approvals is what the retained frame says now.
                    frame @ ServerMsg::ApprovalPending { host: Some(_), .. } if overwrite => {
                        put_approval(&mut st, frame, now);
                    }
                    _ => {}
                }
            }
        }
        // A satellite that is not connected and has been silent is forgotten.
        let gone: Vec<String> = st
            .host_seen
            .iter()
            .filter(|(h, seen)| {
                **h != self.local_host
                    && !st.connected.contains(*h)
                    && now - **seen > HOST_FORGET_AFTER
            })
            .map(|(h, _)| h.clone())
            .collect();
        for host in gone {
            st.host_seen.remove(&host);
            st.host_since.remove(&host);
            st.mother.remove(&host);
            st.reviews.remove(&host);
            st.decisions.retain(|(h, _), _| *h != host);
            st.approvals.retain(|(h, _), _| *h != host);
            st.withheld.retain(|(h, _), _| *h != host);
            st.seeded_mother.remove(&host);
            st.seeded_reviews.remove(&host);
            st.stale_reviews.remove(&host);
        }
        st.withheld
            .retain(|_, (_, since)| now - *since < schedule::APPROVAL_AWAY_LIMIT);
        // A decision past its deadline is no longer waiting (its asker gave up).
        let timed_out: Vec<(String, String)> = st
            .decisions
            .iter()
            .filter(|(_, d)| d.facts.deadline.is_some_and(|deadline| deadline <= now))
            .map(|(k, _)| k.clone())
            .collect();
        for (host, request_id) in timed_out {
            st.decisions.remove(&(host.clone(), request_id.clone()));
            let item = ItemKey::Decision { host, request_id };
            let already_ended = st
                .refs
                .get(&item)
                .is_some_and(|item_ref| st.endings.contains_key(item_ref));
            if !already_ended {
                record_ending(&mut st, &item, bare_ending(PushEndedHow::TimedOut, now));
            }
        }
        if now - st.last_prune >= ChronoDuration::hours(1) {
            st.last_prune = now;
            st.sent.prune(now);
        }
    }

    /// Everything waiting, across hosts, with each item's start and `item_ref`
    /// filled in. A PR seen on two hosts is one item, on the first host that
    /// reported it (and that keeps it for as long as it does).
    fn waiting(&self, st: &mut State, now: DateTime<Utc>) -> Vec<Waiting> {
        let mut out: Vec<Waiting> = st.mother.values().flatten().cloned().collect();

        let mut by_pr: BTreeMap<(String, u64), Vec<&Waiting>> = BTreeMap::new();
        for w in st.reviews.values().flatten() {
            if let ItemKey::Review { repo, number, .. } = &w.key {
                by_pr.entry((repo.clone(), *number)).or_default().push(w);
            }
        }
        let mut chosen = BTreeMap::new();
        for (pr, candidates) in &by_pr {
            let sticky = st
                .review_host
                .get(pr)
                .and_then(|h| candidates.iter().find(|w| w.host == *h));
            let local = candidates.iter().find(|w| w.host == self.local_host);
            let pick = sticky.or(local).or(candidates.first()).copied();
            if let Some(w) = pick {
                chosen.insert(pr.clone(), w.host.clone());
                out.push(w.clone());
            }
        }
        st.review_host = chosen;

        for d in st.decisions.values() {
            out.push(decision_item(&d.host, &d.facts, d.raised));
        }
        for a in st.approvals.values() {
            out.push(approval_item(&a.host, &a.facts, a.raised));
        }

        let present: BTreeSet<ItemKey> = out.iter().map(|w| w.key.clone()).collect();
        for w in &mut out {
            let first = *st.first_seen.entry(w.key.clone()).or_insert(now);
            w.start = Some(w.start.unwrap_or(first));
            w.item_ref = st
                .refs
                .entry(w.key.clone())
                .or_insert_with(new_item_ref)
                .clone();
            w.preexisting = st.preexisting.contains(&w.key);
        }
        st.texts.retain(|k, _| present.contains(k));
        st.first_seen.retain(|k, _| present.contains(k));
        // An approval session keeps its collapse id for a while after its item
        // ends, so a re-ask replaces its own notification in place.
        let ended: Vec<ItemKey> = st
            .refs
            .keys()
            .filter(|k| matches!(k, ItemKey::Approval { .. }) && !present.contains(*k))
            .cloned()
            .collect();
        for k in ended {
            st.ref_ended.entry(k).or_insert(now);
        }
        st.ref_ended
            .retain(|k, ended| !present.contains(k) && now - *ended < APPROVAL_REF_KEEP);
        let State {
            refs, ref_ended, ..
        } = st;
        refs.retain(|k, _| present.contains(k) || ref_ended.contains_key(k));
        st.preexisting.retain(|k| present.contains(k));
        out
    }

    // ── deciding and sending ─────────────────────────────────────────────────

    /// Step every device's schedule at `now` and send what is due, awaiting
    /// each send. [`PushEngine::spawn`] drives the engine from the clock; this
    /// is public so a test can drive it on a fabricated one.
    pub async fn step_at(&self, now: DateTime<Utc>) {
        // The config is read before the state lock is taken: it may read a file.
        // The eligibility is asked before it too: it takes the hub's locks.
        let cfg = (self.config)();
        let eligible = self.eligible_now();
        let (sends, live) = {
            let mut st = self.state.lock().unwrap();
            let sends = self.plan(&mut st, now, &cfg, &eligible);
            let live = self.live_if_enabled(&mut st, now, &cfg, &eligible);
            (sends, live)
        };
        self.send_live(live);
        self.deliver(sends, now).await;
    }

    /// Step every device's schedule and send what is due, without waiting.
    fn run(self: &Arc<Self>, now: DateTime<Utc>) {
        let cfg = (self.config)();
        let eligible = self.eligible_now();
        let (sends, live) = {
            let mut st = self.state.lock().unwrap();
            let sends = self.plan(&mut st, now, &cfg, &eligible);
            let live = self.live_if_enabled(&mut st, now, &cfg, &eligible);
            (sends, live)
        };
        self.send_live(live);
        if sends.is_empty() {
            return;
        }
        let engine = Arc::clone(self);
        tokio::spawn(async move { engine.deliver(sends, now).await });
    }

    /// The live updates due now; none while `[push]` is disabled.
    fn live_if_enabled(
        &self,
        st: &mut State,
        now: DateTime<Utc>,
        cfg: &PushConfig,
        eligible: &Eligible,
    ) -> Vec<(String, ServerMsg)> {
        if cfg.enabled {
            self.live_updates(st, now, eligible)
        } else {
            Vec::new()
        }
    }

    fn plan(
        &self,
        st: &mut State,
        now: DateTime<Utc>,
        cfg: &PushConfig,
        eligible: &Eligible,
    ) -> Vec<Outgoing> {
        // `enabled = false` in the config file takes effect at once. Schedules are
        // dropped, so turning it back on baselines what is waiting then instead of
        // pushing everything that arrived meanwhile.
        if !cfg.enabled {
            st.schedules.clear();
            return Vec::new();
        }
        let schedule_cfg = ScheduleCfg {
            grace: ChronoDuration::seconds(cfg.grace_secs.unwrap_or(120) as i64),
            decision_grace: ChronoDuration::seconds(cfg.decision_grace_secs.unwrap_or(30) as i64),
            approval_grace: ChronoDuration::seconds(cfg.approval_grace_secs.unwrap_or(30) as i64),
        };
        let work_owners = cfg.resolved_work_owners();

        // A revoked or unknown device is dropped, and its record deleted.
        if let Some(registry) = &self.registry {
            for id in st.devices.ids() {
                if registry.standing(&id) != Some(DeviceStanding::Active) {
                    if let Ok(Some(gone)) = st.devices.remove(&id) {
                        st.sent.forget(&gone.push_id);
                        debug!(device = %id, "push record dropped: device is not active");
                    }
                    st.schedules.remove(&id);
                }
            }
        }

        let waiting = self.waiting(st, now);
        let mut reviews_waiting: BTreeMap<String, usize> = BTreeMap::new();
        for w in &waiting {
            if matches!(w.detail, Detail::Review { .. }) {
                *reviews_waiting.entry(w.host.clone()).or_default() += 1;
            }
        }
        let ctx = RenderContext {
            hosts: &cfg.hosts,
            work_owners: &work_owners,
            reviews_waiting: &reviews_waiting,
            now,
        };

        let mut out = Vec::new();
        for id in st.devices.ids() {
            let Some(device) = st.devices.get(&id).cloned() else {
                continue;
            };
            // A device whose token Apple refused as dead waits for a fresh one. Its
            // schedule goes, so registering again baselines what is waiting then.
            if device.apns_token.is_empty() {
                st.schedules.remove(&id);
                continue;
            }
            let fresh = !st.schedules.contains_key(&id);
            let schedule = st.schedules.entry(id.clone()).or_default();
            let mut reachable = device_waiting(
                &waiting,
                device.capabilities,
                &id,
                eligible,
                Some(&*schedule),
            );
            let mut unsent: Vec<(Waiting, bool)> = Vec::new();
            let effects = schedule.step_full(
                now,
                &reachable,
                &device.prefs,
                &schedule_cfg,
                fresh,
                &|w| eligible.attached(&id, w),
                &|w| eligible.away(w),
            );
            if effects.is_empty() {
                continue;
            }
            // An item whose host is away counts only if it was tracked.
            reachable.retain(|w| !eligible.away(w) || schedule.tracks(&w.key));
            let enabled = enabled_waiting(&reachable, &device.prefs, now);
            let badge = enabled.len() as u32;
            for effect in effects {
                match effect {
                    Effect::Alert(w) => match render_alert(&w, &ctx) {
                        Some(r) => out.push(alert(&device, &w, r, badge, now, false)),
                        None => unsent.push((w, true)),
                    },
                    Effect::PassiveAlert(w) => match render_alert(&w, &ctx) {
                        Some(r) => out.push(alert(&device, &w, r, badge, now, true)),
                        None => unsent.push((w, false)),
                    },
                    // Attached to the session with cards: the card is on screen.
                    Effect::Suppressed(_) => {}
                    Effect::Summary { covered, .. } => {
                        for c in &covered {
                            if let Some(r) = render_alert(c, &ctx) {
                                log_line(st, &device, c, r, PushOutcome::Coalesced, now);
                            }
                        }
                        let oldest = enabled.iter().filter_map(|w| w.start).min();
                        let r = render_summary(&enabled, oldest, now);
                        out.push(summary(&device, r, badge, now));
                    }
                    Effect::Withdraw {
                        item,
                        had_notification,
                    } => {
                        let replacement = had_notification
                            .then(|| render_withdrawal(&item, &ctx))
                            .flatten();
                        out.push(match replacement {
                            Some(r) => withdrawal(&device, &item, r, badge, now),
                            None => badge_only(&device, &item, badge, now),
                        });
                    }
                    Effect::Log { item, outcome } => {
                        if let Some(r) = render_alert(&item, &ctx) {
                            log_line(st, &device, &item, r, outcome, now);
                        }
                    }
                }
            }
            // Never told unless the post was enqueued: it is tried again.
            if let Some(schedule) = st.schedules.get_mut(&id) {
                for (w, audible) in &unsent {
                    schedule.not_sent(w, *audible);
                }
            }
        }
        out
    }

    /// Send, in order, one at a time, and log what came of each at `now`. No retry.
    async fn deliver(&self, sends: Vec<Outgoing>, now: DateTime<Utc>) {
        let _gate = self.gate.lock().await;
        for send in sends {
            self.deliver_one(send, now).await;
        }
    }

    /// One send and its log line, with the gate held by the caller. `None` when
    /// the device was removed first.
    async fn deliver_one(&self, send: Outgoing, now: DateTime<Utc>) -> Option<apns::SendResult> {
        let device = {
            let st = self.state.lock().unwrap();
            let found = st
                .devices
                .iter()
                .find(|d| d.push_id == send.push_id)
                .cloned();
            found
        };
        let Some(device) = device else {
            debug!("push: a device was removed before its notification was sent");
            return None;
        };
        if device.apns_token.is_empty() {
            // Apple dropped the token: no request is made and nothing is logged
            // as sent; the device's last result says why.
            let result = apns::SendResult {
                class: PushResultClass::NoToken,
                status: None,
                reason: None,
                env_used: device.environment,
                env_confirmed: None,
            };
            let mut st = self.state.lock().unwrap();
            record_result(&mut st, &send, &result);
            return Some(result);
        }
        let result = self.transport.send(&send.request, &device).await;
        let mut st = self.state.lock().unwrap();
        record_result(&mut st, &send, &result);
        let delivery = Delivery::from(result.clone());
        // `RelayUnreachable` keeps its wire word; it now means "Apple not reached".
        let outcome = |ok: PushOutcome| match &delivery {
            Delivery::Delivered => ok,
            Delivery::Rejected { .. } => PushOutcome::RejectedByApple,
            Delivery::Unreachable => PushOutcome::RelayUnreachable,
        };
        match send.log {
            Some((kind, host, title, body, ok)) => st.sent.append(
                SentLine {
                    ts: now,
                    push_id: send.push_id,
                    kind,
                    host,
                    title,
                    body,
                    outcome: outcome(ok),
                },
                now,
            ),
            None => st
                .sent
                .note_status(&send.push_id, outcome(PushOutcome::DeliveredToApple), now),
        }
        Some(result)
    }
}

/// What a send's result does to the device record: the environment a probe
/// proved, how the send ended, and a dead token forgotten (with its schedule).
fn record_result(st: &mut State, send: &Outgoing, result: &apns::SendResult) {
    let token = &send.request.apns_token;
    if let Some(env) = result.env_confirmed {
        if let Err(e) = st.devices.set_env_confirmed(&send.push_id, token, env) {
            warn!("push environment not saved: {e:#}");
        }
    }
    // Before a dead token is forgotten, while it is still the current one.
    if let Err(e) = st
        .devices
        .set_last_result(&send.push_id, token, result.class)
    {
        warn!("push result not saved: {e:#}");
    }
    if result.class == PushResultClass::DeadToken {
        match st.devices.forget_dead_token(&send.push_id, token) {
            Ok(Some(id)) => {
                warn!(device = %id, "apns refused a token as dead; waiting for a new one");
                st.schedules.remove(&id);
            }
            Ok(None) => {}
            Err(e) => warn!("dead token not cleared: {e:#}"),
        }
    }
}

/// How long Apple holds an approval alert: the broker's own timeout.
fn approval_expiry() -> ChronoDuration {
    ChronoDuration::from_std(crate::approvals::broker::APPROVAL_TIMEOUT)
        .unwrap_or(ChronoDuration::minutes(15))
}

/// The engine heard from `host` at `now`.
fn heard_from(st: &mut State, host: &str, now: DateTime<Utc>) {
    st.host_seen.insert(host.to_string(), now);
    st.host_since.entry(host.to_string()).or_insert(now);
}

/// Record whether `host`'s latest queue frame came from a working fetch.
fn note_review_freshness(st: &mut State, host: &str, current: bool) {
    if current {
        st.stale_reviews.remove(host);
    } else {
        st.stale_reviews.insert(host.to_string());
    }
}

/// Fold a satellite's `approval_pending` into the approval sessions: held with
/// `devices_may_answer` puts or updates the session's item, anything else
/// removes it. The daemon's own frames (no host) are never items: no device can
/// answer a prompt on the primary. True if the waiting set may have changed.
fn put_approval(st: &mut State, msg: ServerMsg, now: DateTime<Utc>) -> bool {
    let ServerMsg::ApprovalPending {
        tag,
        count,
        host: Some(host),
        devices_may_answer,
        agent_class,
        repo,
        repo_owner,
    } = msg
    else {
        return false;
    };
    let first_heard = *st.host_since.get(&host).unwrap_or(&now);
    heard_from(st, &host, now);
    let key = (host.clone(), tag.clone());
    if count == 0 {
        st.withheld.remove(&key);
        let removed = st.approvals.remove(&key).is_some();
        if removed {
            let item = ItemKey::Approval {
                host: host.clone(),
                tag: tag.clone(),
            };
            let ended = PushEnded {
                by_host: Some(vocab::host_label(&host).to_string()),
                ..bare_ending(PushEndedHow::Ended, now)
            };
            record_ending(st, &item, ended);
        }
        return removed;
    }
    if !devices_may_answer {
        // Still held, but no device may answer: the item leaves the waiting set,
        // the request's start is kept (its identity) for APPROVAL_AWAY_LIMIT, so
        // its return is the same request, never a second alert.
        let removed = st.approvals.remove(&key);
        if let Some(a) = removed.as_ref() {
            st.withheld.insert(key, (a.raised, now));
        }
        return removed.is_some();
    }
    let kept = st
        .withheld
        .remove(&key)
        .filter(|(_, since)| now - *since < schedule::APPROVAL_AWAY_LIMIT)
        .map(|(raised, _)| raised);
    if !st.approvals.contains_key(&key) {
        let mut mine: Vec<_> = st
            .approvals
            .iter()
            .filter(|((h, _), _)| *h == host)
            .map(|(k, a)| (a.raised, k.clone()))
            .collect();
        if mine.len() >= MAX_APPROVALS_PER_HOST {
            mine.sort();
            let evict = mine.len() + 1 - MAX_APPROVALS_PER_HOST;
            for (_, k) in mine.into_iter().take(evict) {
                st.approvals.remove(&k);
            }
        }
        // Already held when its host first spoke: counted, never pushed (D8).
        if now - first_heard < APPROVAL_SEED_WINDOW {
            st.preexisting.insert(ItemKey::Approval {
                host: host.clone(),
                tag: tag.clone(),
            });
        }
    }
    let raised = st
        .approvals
        .get(&key)
        .map(|a| a.raised)
        .or(kept)
        .unwrap_or(now);
    st.approvals.insert(
        key,
        ApprovalEntry {
            host,
            facts: ApprovalFacts {
                tag,
                count,
                agent: agent_class,
                repo,
                owner: repo_owner,
            },
            raised,
        },
    );
    true
}

/// Replace the texts kept for `host`'s Mother jobs with those of the jobs that wait.
fn put_mother_texts(st: &mut State, host: &str, jobs: &[MotherJob]) {
    st.texts
        .retain(|k, _| !matches!(k, ItemKey::Mother { host: h, .. } if h == host));
    for job in jobs.iter().filter(|j| job_waits(j)) {
        st.texts.insert(
            ItemKey::Mother {
                host: host.to_string(),
                job_id: job.id.clone(),
            },
            Capture::mother(job),
        );
    }
}

/// Every row of the queue, visible or hidden: review pushes are keyed by the
/// PR, not by the group it sits in.
fn review_rows(queue: &[PrQueueItem], hidden: &[PrQueueItem]) -> Vec<PrQueueItem> {
    queue.iter().chain(hidden).cloned().collect()
}

/// Replace the texts kept for `host`'s requested reviews.
fn put_review_texts(st: &mut State, host: &str, queue: &[PrQueueItem]) {
    st.texts
        .retain(|k, _| !matches!(k, ItemKey::Review { host: h, .. } if h == host));
    for pr in queue.iter().filter(|pr| pr.bucket == "requested") {
        st.texts.insert(
            ItemKey::Review {
                host: host.to_string(),
                repo: pr.repo.clone(),
                number: pr.number,
            },
            Capture::review(pr),
        );
    }
}

/// What a device may do with one item it is told about.
#[derive(Default)]
struct ItemFacts {
    may_answer: bool,
    agent: Option<wire::AgentClass>,
    request_id: Option<String>,
    deadline: Option<DateTime<Utc>>,
    tag: Option<String>,
}

/// The closed facts the app is told about `w`, for `device_id`. Never text.
fn item_facts(st: &State, w: &Waiting, device_id: &str, eligible: &Eligible) -> ItemFacts {
    match &w.key {
        ItemKey::Decision { host, request_id } => {
            let Some(d) = st.decisions.get(&(host.clone(), request_id.clone())) else {
                return ItemFacts::default();
            };
            ItemFacts {
                may_answer: eligible.may_answer_decision(d, device_id),
                agent: d.facts.agent,
                request_id: Some(request_id.clone()),
                deadline: d.facts.deadline,
                tag: None,
            }
        }
        ItemKey::Approval { host, tag } => {
            let may = eligible.may_see_tag(host, tag, device_id);
            ItemFacts {
                may_answer: may,
                agent: st
                    .approvals
                    .get(&(host.clone(), tag.clone()))
                    .and_then(|a| a.facts.agent),
                tag: may.then(|| tag.clone()),
                ..ItemFacts::default()
            }
        }
        _ => ItemFacts::default(),
    }
}

/// What `device_id` is told is waiting: [`device_waiting`] then
/// [`enabled_waiting`]. The one place the two are chained, so `push_waiting`,
/// its badge and a voice summary cannot differ.
#[allow(clippy::too_many_arguments)]
fn device_enabled(
    waiting: &[Waiting],
    device_id: &str,
    eligible: &Eligible,
    now: DateTime<Utc>,
    prefs: &PushPrefs,
    caps: PushCapabilities,
    schedule: Option<&DeviceSchedule>,
) -> Vec<Waiting> {
    let reachable = device_waiting(waiting, caps, device_id, eligible, schedule);
    enabled_waiting(&reachable, prefs, now)
        .into_iter()
        .cloned()
        .collect()
}

/// `push_waiting` for one device. The single filter ([`device_waiting`] then
/// [`enabled_waiting`]) feeds the list and the badge, as it feeds the pushes.
fn waiting_msg(
    st: &State,
    waiting: &[Waiting],
    device_id: &str,
    eligible: &Eligible,
    now: DateTime<Utc>,
) -> ServerMsg {
    let (prefs, caps) = st
        .devices
        .get(device_id)
        .map(|d| (d.prefs.clone(), d.capabilities))
        .unwrap_or_default();
    waiting_msg_with(
        st,
        waiting,
        device_id,
        eligible,
        now,
        &prefs,
        caps,
        st.schedules.get(device_id),
    )
}

/// [`waiting_msg`] with the settings given: `device_id` is whose sharing and
/// eligibility apply, the rest is whose switches and schedule.
#[allow(clippy::too_many_arguments)]
fn waiting_msg_with(
    st: &State,
    waiting: &[Waiting],
    device_id: &str,
    eligible: &Eligible,
    now: DateTime<Utc>,
    prefs: &PushPrefs,
    caps: PushCapabilities,
    schedule: Option<&DeviceSchedule>,
) -> ServerMsg {
    let enabled = device_enabled(waiting, device_id, eligible, now, prefs, caps, schedule);
    let items = enabled
        .iter()
        .map(|w| {
            let facts = item_facts(st, w, device_id, eligible);
            PushWaitingItem {
                item_ref: w.item_ref.clone(),
                kind: w.kind(),
                host: vocab::host_label(&w.host).to_string(),
                ref_: ref_of(w),
                may_answer: facts.may_answer,
                agent_class: facts.agent,
                since: w.start,
                deadline: facts.deadline,
                request_id: facts.request_id,
                tag: facts.tag,
            }
        })
        .collect();
    ServerMsg::PushWaiting {
        items,
        badge: enabled.len() as u32,
    }
}

/// A comparable form of a `PushWaiting`, to tell whether a device's list changed.
fn live_key(msg: &ServerMsg) -> Option<String> {
    serde_json::to_string(msg).ok()
}

/// Forget endings older than [`ENDING_KEEP`].
fn prune_endings(st: &mut State, now: DateTime<Utc>) {
    st.endings.retain(|_, e| now - e.at < ENDING_KEEP);
}

/// An ending nobody is credited with.
fn bare_ending(how: PushEndedHow, at: DateTime<Utc>) -> PushEnded {
    PushEnded {
        how,
        by_device: None,
        by_host: None,
        at,
    }
}

/// Remember how `item` ended, if it has a reference; the oldest ending goes
/// past [`MAX_ENDINGS`].
fn record_ending(st: &mut State, item: &ItemKey, ended: PushEnded) {
    let Some(item_ref) = st.refs.get(item).cloned() else {
        return;
    };
    prune_endings(st, ended.at);
    if st.endings.len() >= MAX_ENDINGS && !st.endings.contains_key(&item_ref) {
        let oldest = st
            .endings
            .iter()
            .min_by_key(|(_, e)| e.at)
            .map(|(r, _)| r.clone());
        if let Some(r) = oldest {
            st.endings.remove(&r);
        }
    }
    st.endings.insert(item_ref, ended);
}

// ── building a request ───────────────────────────────────────────────────────

fn new_item_ref() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn kind_word(kind: PushKind) -> &'static str {
    kind.as_str()
}

#[allow(clippy::too_many_arguments)]
fn request(
    device: &PushDevice,
    collapse_id: &str,
    thread_id: &str,
    level: InterruptionLevel,
    priority: u8,
    expiration: DateTime<Utc>,
    text: Option<&Rendered>,
    badge: u32,
    data: RelayData,
) -> RelayRequest {
    // The extension never runs for an approval, whatever the build can do.
    let enrichable = data.kind != PushKind::Approval.as_str();
    RelayRequest {
        push_id: device.push_id.clone(),
        apns_token: device.apns_token.clone(),
        environment: device.environment,
        push_type: PushType::Alert,
        priority,
        expiration_unix: expiration.timestamp(),
        collapse_id: collapse_id.to_string(),
        thread_id: thread_id.to_string(),
        interruption_level: level,
        title: text.map(|t| t.title.clone()),
        body: text.map(|t| t.body.clone()),
        badge,
        // The extension runs only for a push that says so (W16).
        mutable_content: device.capabilities.nse && enrichable,
        data,
    }
}

fn data_for(w: &Waiting, resolved: bool) -> RelayData {
    RelayData {
        item: w.item_ref.clone(),
        kind: kind_word(w.kind()).to_string(),
        host: vocab::host_label(&w.host).to_string(),
        ref_: ref_of(w),
        resolved: resolved.then_some(true),
    }
}

/// The short reference the app may show for an item: none for a decision or an
/// approval (the agent's name is in the text only).
fn ref_of(w: &Waiting) -> Option<String> {
    match w.detail {
        Detail::Decision { .. } | Detail::Approval { .. } => None,
        _ => vocab::item_ref_text(w),
    }
}

/// An item's own notification. `quiet` (an approval's re-ask) sends it passive.
fn alert(
    device: &PushDevice,
    w: &Waiting,
    text: Rendered,
    badge: u32,
    now: DateTime<Utc>,
    quiet: bool,
) -> Outgoing {
    let (level, expiry) = match &w.detail {
        Detail::Decision { deadline, .. } => (
            InterruptionLevel::TimeSensitive,
            deadline.unwrap_or(now + DEFAULT_EXPIRY),
        ),
        // A held request times out after the broker's deadline.
        Detail::Approval { .. } => (InterruptionLevel::TimeSensitive, now + approval_expiry()),
        _ => (InterruptionLevel::Active, now + DEFAULT_EXPIRY),
    };
    let level = if quiet {
        InterruptionLevel::Passive
    } else {
        level
    };
    Outgoing {
        push_id: device.push_id.clone(),
        request: request(
            device,
            &w.item_ref,
            vocab::host_label(&w.host),
            level,
            10,
            expiry,
            Some(&text),
            badge,
            data_for(w, false),
        ),
        log: Some((
            kind_word(w.kind()).to_string(),
            vocab::host_label(&w.host).to_string(),
            text.title,
            text.body,
            PushOutcome::DeliveredToApple,
        )),
    }
}

fn summary(device: &PushDevice, text: Rendered, badge: u32, now: DateTime<Utc>) -> Outgoing {
    Outgoing {
        push_id: device.push_id.clone(),
        request: request(
            device,
            "summary",
            "summary",
            InterruptionLevel::Active,
            10,
            now + DEFAULT_EXPIRY,
            Some(&text),
            badge,
            RelayData {
                item: "summary".to_string(),
                kind: "summary".to_string(),
                host: "all".to_string(),
                ref_: None,
                resolved: None,
            },
        ),
        log: Some((
            "summary".to_string(),
            "all".to_string(),
            text.title,
            text.body,
            PushOutcome::DeliveredToApple,
        )),
    }
}

/// The passive replacement of a delivered notification, in place (same collapse id).
fn withdrawal(
    device: &PushDevice,
    w: &Waiting,
    text: Rendered,
    badge: u32,
    now: DateTime<Utc>,
) -> Outgoing {
    Outgoing {
        push_id: device.push_id.clone(),
        request: request(
            device,
            &w.item_ref,
            vocab::host_label(&w.host),
            InterruptionLevel::Passive,
            10,
            now + DEFAULT_EXPIRY,
            Some(&text),
            badge,
            data_for(w, true),
        ),
        log: Some((
            kind_word(w.kind()).to_string(),
            vocab::host_label(&w.host).to_string(),
            text.title,
            text.body,
            PushOutcome::Withdrawn,
        )),
    }
}

/// A push that only corrects the badge: no title, no body, no sound.
fn badge_only(device: &PushDevice, w: &Waiting, badge: u32, now: DateTime<Utc>) -> Outgoing {
    Outgoing {
        push_id: device.push_id.clone(),
        request: request(
            device,
            &w.item_ref,
            vocab::host_label(&w.host),
            InterruptionLevel::Passive,
            5,
            now + DEFAULT_EXPIRY,
            None,
            badge,
            data_for(w, true),
        ),
        log: None,
    }
}

/// A line for something that is logged but not sent.
fn log_line(
    st: &mut State,
    device: &PushDevice,
    w: &Waiting,
    text: Rendered,
    outcome: PushOutcome,
    now: DateTime<Utc>,
) {
    st.sent.append(
        SentLine {
            ts: now,
            push_id: device.push_id.clone(),
            kind: kind_word(w.kind()).to_string(),
            host: vocab::host_label(&w.host).to_string(),
            title: text.title,
            body: text.body,
            outcome,
        },
        now,
    );
}

/// A [`ConfigSource`] that re-reads `[push]` from the config file (at most every
/// two seconds), so `nostromo push host` takes effect without a restart. A file
/// that cannot be read keeps the last good table.
pub fn config_from_file(startup: PushConfig) -> ConfigSource {
    config_reloading(startup, Duration::from_secs(2), || {
        Ok(crate::config::Config::load(None)?.push)
    })
}

/// A reload can start or stop a PHI exemption after startup: say so, names only.
fn log_phi_exemption_change(old: &PushConfig, new: &PushConfig) {
    let (before, after) = (old.exempted_phi_repos(), new.exempted_phi_repos());
    if before != after {
        let config_file = crate::config::default_config_path()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "(unknown)".to_string());
        info!(
            config = %config_file,
            "PHI repository exemption changed on reload (phi_repos_exempt): now {}",
            if after.is_empty() { "none".to_string() } else { after.join(", ") }
        );
    }
}

/// [`config_from_file`] over any loader, so the reload rules can be tested: the
/// table is re-read at most every `every`; a loader error (a file that does not
/// parse) is logged at warn and the last good table is kept; an absent table
/// keeps the last good one too.
fn config_reloading(
    startup: PushConfig,
    every: Duration,
    load: impl Fn() -> anyhow::Result<Option<PushConfig>> + Send + Sync + 'static,
) -> ConfigSource {
    let memo = Mutex::new((std::time::Instant::now(), startup));
    Arc::new(move || {
        let mut memo = memo.lock().unwrap();
        if memo.0.elapsed() >= every {
            match load() {
                Ok(Some(push)) => {
                    log_phi_exemption_change(&memo.1, &push);
                    memo.1 = push;
                }
                Ok(None) => {}
                Err(e) => warn!("push config not reloaded, keeping the last good one: {e:#}"),
            }
            memo.0 = std::time::Instant::now();
        }
        memo.1.clone()
    })
}

/// The host label of the daemon's own frames: `host_name`, else the OS host
/// name's first label, lower-cased; `local` if neither is usable.
pub fn local_host_label(configured: Option<&str>) -> String {
    let name = configured.map(str::to_string).or_else(|| {
        hostname::get()
            .ok()
            .and_then(|h| h.into_string().ok())
            .and_then(|h| h.split('.').next().map(str::to_ascii_lowercase))
    });
    name.filter(|n| crate::config::valid_host_name(n))
        .unwrap_or_else(|| "local".to_string())
}

/// What the host classification says about `host` (absent = work).
pub fn host_class(cfg: &PushConfig, host: &str) -> HostClass {
    cfg.hosts.get(host).copied().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::OnceLock;

    fn pc(dir: &Path) -> PushConfig {
        PushConfig {
            state_dir: Some(dir.join("push")),
            ..Default::default()
        }
    }

    /// An engine that sends nowhere: the recording transport.
    fn test_engine(source: ConfigSource) -> Option<Arc<PushEngine>> {
        PushEngine::with_sender(
            source,
            "local".into(),
            None,
            Arc::new(transport::RecordingTransport::new()),
            SenderInfo::default(),
        )
    }

    fn decision_frame(request_id: &str) -> ServerMsg {
        ServerMsg::DecisionRequest {
            tag: "t".into(),
            request_id: request_id.into(),
            prompt: "Which one?".into(),
            detail: None,
            choices: vec![],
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

    /// The text kept for a decision goes with the decision: not only at the next plan, but at once,
    /// so a flood of requests cannot grow the text map between plans.
    #[test]
    fn a_flood_of_decisions_never_holds_more_texts_than_the_per_host_cap() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = pc(dir.path());
        let engine = test_engine(Arc::new(move || cfg.clone())).expect("engine");
        for i in 0..MAX_DECISIONS_PER_HOST * 3 {
            engine.ingest(decision_frame(&format!("r{i}")), Utc::now());
        }
        let st = engine.state.lock().unwrap();
        assert_eq!(st.decisions.len(), MAX_DECISIONS_PER_HOST);
        assert_eq!(st.texts.len(), MAX_DECISIONS_PER_HOST);
    }

    /// Slack (and Fred's `fred_state`, which carries Slack rows) never reaches
    /// the push engine: `ingest` takes a fixed list of frames, and none of
    /// these is on it. Nothing is folded in, kept or planned.
    #[test]
    fn the_push_engine_never_ingests_slack_or_fred_frames() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = pc(dir.path());
        let engine = test_engine(Arc::new(move || cfg.clone())).expect("engine");
        let frames: Vec<ServerMsg> = [
            serde_json::json!({
                "type": "slack_state",
                "status": {"source": "slack", "state": "checked", "has_data": true},
                "mark_read_available": true,
                "conversations": [{"id": "C1", "kind": "public", "name": "n",
                                   "unread": 1, "mentions": 1, "section": "unread"}]
            }),
            serde_json::json!({
                "type": "slack_conversation", "request_id": "r", "conversation": "C1",
                "messages": [{"ts": "1.000001", "user_name": "u",
                              "at": "2030-01-01T00:00:01Z",
                              "segments": [{"t": "text", "text": "x"}]}],
                "has_more": false
            }),
        ]
        .into_iter()
        .map(|v| serde_json::from_value(v).expect("a frame"))
        .collect();
        let mut frames = frames;
        frames.push(ServerMsg::fred_state(
            Default::default(),
            Default::default(),
            Some(crate::data::fred_needs_you::NeedsYouSnapshot {
                rows: vec![crate::data::fred_needs_you::NeedsYouRow {
                    id: "slack:C1:1".into(),
                    source: crate::data::fred_needs_you::FredSourceKind::Slack,
                    kind: crate::data::fred_needs_you::NeedsYouKind::SlackDm,
                    title: "t".into(),
                    from: None,
                    at: None,
                    account: None,
                    web_link: None,
                    join_url: None,
                    dimmed: false,
                }],
                count: 1,
                ..Default::default()
            }),
            Vec::new(),
        ));
        for frame in frames {
            let what = format!("{:?}", std::mem::discriminant(&frame));
            assert!(!engine.ingest(frame, Utc::now()), "{what} was ingested");
        }
        let st = engine.state.lock().unwrap();
        assert!(st.decisions.is_empty());
        assert!(st.texts.is_empty());
    }

    #[test]
    fn a_resolved_decision_loses_its_text_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = pc(dir.path());
        let engine = test_engine(Arc::new(move || cfg.clone())).expect("engine");
        engine.ingest(decision_frame("r1"), Utc::now());
        assert_eq!(engine.state.lock().unwrap().texts.len(), 1);
        engine.ingest(
            ServerMsg::DecisionResolved {
                tag: "t".into(),
                request_id: "r1".into(),
                resolution: crate::ipc::protocol::DecisionResolution::Answered,
                choice_id: None,
                host: None,
                by_device: None,
            },
            Utc::now(),
        );
        assert!(engine.state.lock().unwrap().texts.is_empty());
    }

    #[tokio::test]
    async fn the_config_is_never_read_while_the_state_lock_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let base = pc(dir.path());
        let engine_cell: Arc<OnceLock<std::sync::Weak<PushEngine>>> = Arc::new(OnceLock::new());
        let held = Arc::new(AtomicBool::new(false));
        let reads = Arc::new(AtomicUsize::new(0));
        let source: ConfigSource = {
            let (cell, held, reads) = (
                Arc::clone(&engine_cell),
                Arc::clone(&held),
                Arc::clone(&reads),
            );
            Arc::new(move || {
                if let Some(engine) = cell.get().and_then(std::sync::Weak::upgrade) {
                    reads.fetch_add(1, Ordering::SeqCst);
                    // A lock that cannot be taken here is held by the caller.
                    if engine.state.try_lock().is_err() {
                        held.store(true, Ordering::SeqCst);
                    }
                }
                base.clone()
            })
        };
        let engine = test_engine(source).expect("an enabled engine");
        engine_cell.set(Arc::downgrade(&engine)).unwrap();

        engine.step_at(Utc::now()).await;
        engine.run(Utc::now());

        assert!(reads.load(Ordering::SeqCst) >= 2, "the config was read");
        assert!(
            !held.load(Ordering::SeqCst),
            "the config source ran with the engine's state lock held"
        );
    }

    #[test]
    fn a_config_that_stops_parsing_keeps_the_last_good_table_and_a_fixed_one_is_picked_up() {
        let dir = tempfile::tempdir().unwrap();
        let startup = pc(dir.path());
        let answers: Arc<Mutex<Vec<anyhow::Result<Option<PushConfig>>>>> =
            Arc::new(Mutex::new(vec![
                Err(anyhow::anyhow!("expected `=` at line 3")),
                Ok(None),
                Ok(Some(PushConfig {
                    grace_secs: Some(7),
                    ..startup.clone()
                })),
            ]));
        let source = {
            let answers = Arc::clone(&answers);
            config_reloading(startup.clone(), Duration::ZERO, move || {
                answers.lock().unwrap().remove(0)
            })
        };
        assert_eq!(
            source().grace_secs,
            None,
            "a parse error keeps the last good table"
        );
        assert_eq!(source().grace_secs, None, "an absent table keeps it too");
        assert_eq!(
            source().grace_secs,
            Some(7),
            "a fixed file is picked up without a restart"
        );
    }

    #[test]
    fn the_table_is_re_read_at_most_once_per_interval() {
        let dir = tempfile::tempdir().unwrap();
        let loads = Arc::new(AtomicUsize::new(0));
        let source = {
            let loads = Arc::clone(&loads);
            config_reloading(pc(dir.path()), Duration::from_secs(3600), move || {
                loads.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            })
        };
        for _ in 0..5 {
            source();
        }
        assert_eq!(
            loads.load(Ordering::SeqCst),
            0,
            "inside the interval nothing is re-read"
        );
    }

    /// What a device was last given, and the sent log, as they are now: the two
    /// stores a watch's read must leave exactly as it found them.
    fn live_and_sent(engine: &PushEngine) -> (Vec<(String, String, DateTime<Utc>)>, String) {
        let st = engine.state.lock().unwrap();
        let live = st
            .live
            .iter()
            .map(|(id, l)| (id.clone(), l.last.clone(), l.at))
            .collect();
        (live, format!("{:?}", st.sent))
    }

    /// A watch has no push registration and is never told anything on its own:
    /// reading its list is not a delivery. It must not become a "device the
    /// engine has told" (the live map), nor leave a line in the sent log.
    #[test]
    fn reading_a_watchs_waiting_list_leaves_the_live_map_and_the_sent_log_as_they_were() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = pc(dir.path());
        let engine = test_engine(Arc::new(move || cfg.clone())).expect("engine");
        let (reply, _rx) = mpsc::unbounded_channel();
        engine.dispatch(
            &ClientMsg::RegisterPush {
                apns_token: "ab".repeat(32),
                environment: wire::PushEnvironment::Sandbox,
                tz: "UTC".into(),
                capabilities: wire::PushCapabilities {
                    approvals: true,
                    ..Default::default()
                },
            },
            PeerTrust::Paired,
            Some("phone-1"),
            &reply,
        );
        let now = Utc::now();
        engine.ingest(decision_frame("req-1"), now);
        // The phone was given its list (the live map holds it), and one line is
        // in the sent log: both are non-empty, so "unchanged" means something.
        let phone_list = engine.waiting_at("phone-1", now);
        {
            let mut st = engine.state.lock().unwrap();
            let push_id = st
                .devices
                .get("phone-1")
                .expect("registered")
                .push_id
                .clone();
            st.sent.append(
                SentLine {
                    ts: now,
                    push_id,
                    kind: "decision".into(),
                    host: "local".into(),
                    title: "t".into(),
                    body: "b".into(),
                    outcome: wire::PushOutcome::DeliveredToApple,
                },
                now,
            );
        }
        let before = live_and_sent(&engine);
        assert_eq!(before.0.len(), 1, "control: the phone's list was recorded");

        for companion in [Some("phone-1"), None, Some("a-phone-that-is-gone")] {
            let list = engine.waiting_for_watch("watch-1", companion, now);
            // It did read the waiting set (the decision), not nothing.
            match (&list, &phone_list) {
                (
                    ServerMsg::PushWaiting { badge, .. },
                    ServerMsg::PushWaiting {
                        badge: phone_badge, ..
                    },
                ) => assert_eq!(badge, phone_badge, "{companion:?}"),
                other => panic!("push_waiting expected: {other:?}"),
            }
            // Later too: a read well past the live gap changes nothing either.
            engine.waiting_for_watch("watch-1", companion, now + ChronoDuration::hours(1));
        }

        let after = live_and_sent(&engine);
        assert_eq!(before, after);
        assert!(
            !after.0.iter().any(|(id, ..)| id == "watch-1"),
            "the watch became a device the engine has told"
        );
    }

    fn register(engine: &PushEngine, device_id: &str, token_byte: &str) {
        let (reply, _rx) = mpsc::unbounded_channel();
        engine.dispatch(
            &ClientMsg::RegisterPush {
                apns_token: token_byte.repeat(32),
                environment: wire::PushEnvironment::Sandbox,
                tz: "UTC".into(),
                capabilities: wire::PushCapabilities {
                    approvals: true,
                    ..Default::default()
                },
            },
            PeerTrust::Paired,
            Some(device_id),
            &reply,
        );
    }

    /// A voice summary reads a device's waiting list the way `push_waiting`
    /// does but is never a delivery: the live map (what a device was last
    /// given, which a later change is measured from) and the sent log are
    /// exactly as they were, for a device that was given a list, one that never
    /// was and one the engine does not know. `waiting_at` is the control: it
    /// does record.
    #[test]
    fn reading_a_voice_waiting_list_leaves_the_live_map_and_the_sent_log_as_they_were() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = pc(dir.path());
        let engine = test_engine(Arc::new(move || cfg.clone())).expect("engine");
        register(&engine, "phone-1", "ab");
        register(&engine, "phone-2", "cd");
        let now = Utc::now();
        engine.ingest(decision_frame("req-1"), now);
        // phone-1 was given its list; a second decision then arrives, so a read
        // that recorded would move what phone-1 was "last given".
        let first = engine.waiting_at("phone-1", now);
        engine.ingest(decision_frame("req-2"), now);
        {
            let mut st = engine.state.lock().unwrap();
            let push_id = st
                .devices
                .get("phone-1")
                .expect("registered")
                .push_id
                .clone();
            st.sent.append(
                SentLine {
                    ts: now,
                    push_id,
                    kind: "decision".into(),
                    host: "local".into(),
                    title: "t".into(),
                    body: "b".into(),
                    outcome: wire::PushOutcome::DeliveredToApple,
                },
                now,
            );
        }
        let before = live_and_sent(&engine);
        assert_eq!(before.0.len(), 1, "control: only phone-1 was given a list");

        for at in [now, now + ChronoDuration::hours(1)] {
            for device in ["phone-1", "phone-2", "a-device-nobody-registered"] {
                let _ = engine.voice_waiting(device, at);
            }
        }
        assert_eq!(live_and_sent(&engine), before);

        // It did read the waiting set: the list and the badge are the ones
        // `push_waiting` gives the same device, item for item.
        let voice = engine.voice_waiting("phone-1", now);
        assert!(!voice.items.is_empty(), "control: the decisions are listed");
        match engine.waiting_at("phone-2", now) {
            ServerMsg::PushWaiting { badge, items } => {
                assert_eq!(voice.badge, badge, "the badge is push_waiting's");
                assert_eq!(voice.items.len(), items.len());
                assert_eq!(voice.badge as usize, items.len());
            }
            other => panic!("push_waiting expected: {other:?}"),
        }
        assert!(matches!(first, ServerMsg::PushWaiting { .. }));
        // Control: `waiting_at` is a delivery and does move the live map.
        assert_ne!(live_and_sent(&engine), before);
    }

    /// What a device turned off is absent from its voice list and its badge, as
    /// from `push_waiting`: one filter, three readers.
    #[test]
    fn a_kind_the_device_turned_off_is_absent_from_its_voice_list_and_badge() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = pc(dir.path());
        let engine = test_engine(Arc::new(move || cfg.clone())).expect("engine");
        register(&engine, "phone-1", "ab");
        let now = Utc::now();
        engine.ingest(decision_frame("req-1"), now);
        let on = engine.voice_waiting("phone-1", now);
        assert_eq!(on.items.len(), 1, "control: the decision is listed");
        assert_eq!(on.items[0].kind, PushKind::Decision);
        assert_eq!(on.badge, 1);

        let (reply, _rx) = mpsc::unbounded_channel();
        engine.dispatch(
            &ClientMsg::SetPushPrefs {
                prefs: wire::PushPrefs {
                    kinds: wire::PushKinds {
                        decision: false,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            },
            PeerTrust::Paired,
            Some("phone-1"),
            &reply,
        );
        let off = engine.voice_waiting("phone-1", now);
        assert!(off.items.is_empty(), "{off:?}");
        assert_eq!(off.badge, 0);
        match engine.waiting_at("phone-1", now) {
            ServerMsg::PushWaiting { badge, items } => {
                assert_eq!((badge, items.len()), (0, 0));
            }
            other => panic!("push_waiting expected: {other:?}"),
        }
    }

    /// A decision on a registered sensitive tag, and a Mother job queued from a
    /// work item, are marked sensitive in the voice list whatever their agent;
    /// an ordinary decision is not.
    #[test]
    fn a_voice_item_on_a_sensitive_tag_or_job_is_marked_sensitive() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = pc(dir.path());
        let engine = test_engine(Arc::new(move || cfg.clone())).expect("engine");
        register(&engine, "phone-1", "ab");
        let now = Utc::now();
        engine.ingest(decision_frame("req-plain"), now);
        let before = engine.voice_waiting("phone-1", now);
        assert_eq!(before.items.len(), 1, "control");
        assert!(
            !before.items[0].sensitive,
            "control: not on a sensitive tag"
        );
        let tags = SensitiveTags::in_memory();
        tags.mark_tag("t");
        tags.mark_job("20261126T100000Z-0a1b2c3d");
        engine.set_sensitive_tags(tags);
        let after = engine.voice_waiting("phone-1", now);
        assert_eq!(after.items.len(), 1, "still counted");
        assert!(after.items[0].sensitive, "{after:?}");
        assert_eq!(after.badge, 1);

        // A Mother job registered as sensitive, and one that is not.
        let job = |id: &str| -> crate::mother::MotherJob {
            serde_json::from_value(serde_json::json!({
                "id": id, "state": "awaiting", "paused_reason": "user",
                "paused_at": now.to_rfc3339(), "title": "t", "repo": "r",
            }))
            .unwrap()
        };
        engine.ingest(
            ServerMsg::MotherJobs {
                jobs: vec![
                    job("20261126T100000Z-0a1b2c3d"),
                    job("20261126T100000Z-0a1b2c3e"),
                ],
                host: None,
            },
            now,
        );
        let voice = engine.voice_waiting("phone-1", now);
        let mothers: Vec<_> = voice
            .items
            .iter()
            .filter(|i| i.kind == PushKind::Mother)
            .collect();
        assert_eq!(mothers.len(), 2, "both counted: {voice:?}");
        for m in mothers {
            let id = m.join.as_deref().unwrap();
            assert_eq!(m.sensitive, id.ends_with('d'), "{id}");
        }
    }
}
