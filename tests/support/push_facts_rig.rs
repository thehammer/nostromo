//! A push engine with a device registry, for the P1 tests (answer facts on
//! `push_waiting` / `push_detail`, the endings ring, live updates to a device).
//!
//! Included with `#[path = "support/push_facts_rig.rs"] mod facts_rig;` by
//! `tests/push_answer_facts.rs`, `tests/push_approval_privacy.rs` and
//! `tests/push_approval_fixtures.rs`.
//!
//! What it is: a real `PushEngine` over a recording transport (no Apple call, ever),
//! built over a real `DeviceRegistry` in a temporary directory, so a device has a
//! kind and may hold an Act key exactly as the daemon sees it, plus an
//! `ApprovalEligibility` double that says which satellite hosts accept which device.
//! The clock is always injected: frames go in through `ingest(frame, now)`, the
//! engine is stepped with `step_at(now)`, and a device's lists are read with
//! `waiting_at` / `detail_at`. Nothing here reads a wall clock hour.

#![allow(dead_code, clippy::too_many_arguments)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, Duration, Utc};
use nostromo::config::PushConfig;
use nostromo::data::perri_queue::PrQueueItem;
use nostromo::ipc::devices::{DeviceKind, DeviceRegistry};
use nostromo::ipc::peer::PeerTrust;
use nostromo::ipc::protocol::{
    ClientMsg, DecisionChoice, DecisionResolution, DecisionStay, ServerMsg,
};
use nostromo::mother::MotherJob;
use nostromo::push::transport::RecordingTransport;
use nostromo::push::wire::{
    AgentClass, HostClass, Presence, PushCapabilities, PushEnded, PushEnvironment, PushPrefs,
    PushWaitingItem,
};
use nostromo::push::{ApprovalEligibility, ConfigSource, Dispatched, PushEngine, SenderInfo};
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::sync::mpsc;

/// The primary's own host name: what a frame with no `host` is labelled.
pub const LOCAL: &str = "tokyo";
/// A personal satellite and a work one.
pub const PERSONAL: &str = "sendai";
pub const WORK: &str = "kobe";

/// 10:00 UTC today: outside default quiet hours.
pub fn base() -> DateTime<Utc> {
    Utc::now()
        .date_naive()
        .and_hms_opt(10, 0, 0)
        .unwrap()
        .and_utc()
}

pub fn secs(n: i64) -> Duration {
    Duration::seconds(n)
}

pub fn millis(n: i64) -> Duration {
    Duration::milliseconds(n)
}

// ── the eligibility the primary would inject ─────────────────────────────────

/// Which `(host, device)` pairs a satellite host accepts, and which hosts' uplinks are down.
#[derive(Default)]
pub struct Eligibility {
    may: Mutex<BTreeSet<(String, String)>>,
    away: Mutex<BTreeSet<String>>,
}

impl Eligibility {
    pub fn allow(&self, host: &str, device: &str) {
        self.may
            .lock()
            .unwrap()
            .insert((host.to_string(), device.to_string()));
    }
    pub fn revoke(&self, host: &str, device: &str) {
        self.may
            .lock()
            .unwrap()
            .remove(&(host.to_string(), device.to_string()));
    }
    pub fn uplink_drops(&self, host: &str) {
        self.away.lock().unwrap().insert(host.to_string());
    }
}

impl ApprovalEligibility for Eligibility {
    fn may_answer(&self, host: &str, device_id: &str) -> bool {
        !self.away.lock().unwrap().contains(host)
            && self
                .may
                .lock()
                .unwrap()
                .contains(&(host.to_string(), device_id.to_string()))
    }
    fn attached_with_cards(&self, _device_id: &str, _host: &str, _tag: &str) -> bool {
        false
    }
    fn session_shared(&self, host: &str, _tag: &str) -> bool {
        !self.away.lock().unwrap().contains(host)
    }
    fn host_settled(&self, host: &str) -> bool {
        !self.away.lock().unwrap().contains(host)
    }
}

// ── a device's Act key, written from the contract ────────────────────────────

struct ActKey {
    pair: EcdsaKeyPair,
}

impl ActKey {
    fn new() -> Self {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        Self { pair }
    }
    fn public_b64(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.pair.public_key().as_ref())
    }
    fn key_id(&self) -> String {
        URL_SAFE_NO_PAD.encode(Sha256::digest(self.pair.public_key().as_ref()))[..16].to_string()
    }
    fn grant_proof(&self, device_id: &str, grant_id: &str, challenge: &str) -> String {
        let msg = format!(
            "nostromo-act-grant/1\n{device_id}\n{grant_id}\n{challenge}\n{}",
            self.key_id()
        );
        let rng = SystemRandom::new();
        URL_SAFE_NO_PAD.encode(self.pair.sign(&rng, msg.as_bytes()).unwrap().as_ref())
    }
}

// ── the rig ──────────────────────────────────────────────────────────────────

pub type SinkLog = Arc<Mutex<Vec<(String, ServerMsg)>>>;

pub struct FactsRig {
    pub engine: Arc<PushEngine>,
    pub registry: Arc<DeviceRegistry>,
    pub elig: Arc<Eligibility>,
    pub transport: Arc<RecordingTransport>,
    pub sink: SinkLog,
    tmp: TempDir,
    _reg_tmp: TempDir,
    tx: mpsc::UnboundedSender<ServerMsg>,
    rx: mpsc::UnboundedReceiver<ServerMsg>,
    tokens: BTreeMap<String, String>,
    next_token: u8,
}

impl FactsRig {
    /// `sendai` is a personal satellite and `kobe` a work one; the primary is `tokyo`.
    pub fn new() -> Self {
        Self::with_config(|_| {})
    }

    pub fn with_config(edit: impl FnOnce(&mut PushConfig)) -> Self {
        let tmp = TempDir::new().unwrap();
        let reg_tmp = TempDir::new().unwrap();
        let registry = Arc::new(DeviceRegistry::load(reg_tmp.path().join("devices.json")).unwrap());
        let mut cfg = PushConfig {
            state_dir: Some(tmp.path().join("push")),
            ..Default::default()
        };
        cfg.hosts.insert(PERSONAL.to_string(), HostClass::Personal);
        cfg.hosts.insert(WORK.to_string(), HostClass::Work);
        edit(&mut cfg);
        let cfg = Arc::new(Mutex::new(cfg));
        let source: ConfigSource = Arc::new(move || cfg.lock().unwrap().clone());
        let transport = Arc::new(RecordingTransport::new());
        let engine = PushEngine::with_sender(
            source,
            LOCAL.into(),
            Some(Arc::clone(&registry)),
            transport.clone(),
            SenderInfo::default(),
        )
        .expect("an engine");
        let elig = Arc::new(Eligibility::default());
        engine.set_approval_eligibility(Arc::clone(&elig) as Arc<dyn ApprovalEligibility>);
        let sink: SinkLog = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            engine,
            registry,
            elig,
            transport,
            sink,
            tmp,
            _reg_tmp: reg_tmp,
            tx,
            rx,
            tokens: BTreeMap::new(),
            next_token: 0xa0,
        }
    }

    /// Route what the engine sends a device on its own into `self.sink`.
    pub fn record_sink(&self) {
        let sink = Arc::clone(&self.sink);
        self.engine
            .set_device_sink(Arc::new(move |device: &str, msg: ServerMsg| {
                sink.lock().unwrap().push((device.to_string(), msg));
            }));
    }

    /// What the sink was given since the last call.
    pub fn take_sink(&self) -> Vec<(String, ServerMsg)> {
        std::mem::take(&mut *self.sink.lock().unwrap())
    }

    pub fn state_dir(&self) -> PathBuf {
        self.tmp.path().join("push")
    }

    // ── devices ──────────────────────────────────────────────────────────────

    /// A paired device of `kind` in the registry (holding Act when `act`) that has
    /// registered for push. Returns its device id.
    pub fn phone(
        &mut self,
        name: &str,
        kind: DeviceKind,
        act: bool,
        caps: PushCapabilities,
    ) -> String {
        let minted = self
            .registry
            .redeem(name, kind, None, None)
            .expect("a device record");
        if act {
            let key = ActKey::new();
            let now = std::time::Instant::now();
            let (id, raise) = self
                .registry
                .raise_act(&minted.device_id, now)
                .expect("an Act raise");
            self.registry
                .confirm_act(
                    &id,
                    &raise.grant_id,
                    &key.public_b64(),
                    &key.grant_proof(&id, &raise.grant_id, &raise.challenge),
                    now,
                )
                .expect("Act confirmed");
        }
        self.register_push(&minted.device_id, caps);
        minted.device_id
    }

    pub fn iphone(&mut self, name: &str, act: bool) -> String {
        self.phone(name, DeviceKind::Iphone, act, approvals())
    }

    fn register_push(&mut self, device: &str, caps: PushCapabilities) {
        self.next_token = self.next_token.wrapping_add(1);
        let token = format!("{:02x}", self.next_token).repeat(32);
        self.tokens.insert(device.to_string(), token.clone());
        let replies = self.paired(
            device,
            &ClientMsg::RegisterPush {
                apns_token: token,
                environment: PushEnvironment::Sandbox,
                tz: "UTC".to_string(),
                capabilities: caps,
            },
        );
        assert!(
            matches!(replies.last(), Some(ServerMsg::PushStatus(_))),
            "registered: {replies:?}"
        );
    }

    pub fn token_of(&self, device: &str) -> String {
        self.tokens[device].clone()
    }

    pub fn paired(&mut self, device: &str, msg: &ClientMsg) -> Vec<ServerMsg> {
        let handled = self
            .engine
            .dispatch(msg, PeerTrust::Paired, Some(device), &self.tx);
        assert_eq!(handled, Dispatched::Handled, "{msg:?}");
        let mut out = Vec::new();
        while let Ok(m) = self.rx.try_recv() {
            out.push(m);
        }
        out
    }

    pub fn set_prefs(&mut self, device: &str, prefs: PushPrefs) {
        let replies = self.paired(device, &ClientMsg::SetPushPrefs { prefs });
        assert!(matches!(replies.last(), Some(ServerMsg::PushStatus(_))));
    }

    // ── time and sources ─────────────────────────────────────────────────────

    /// Seed every host (and the primary) with empty snapshots at `t` and take every
    /// registered device's baseline step.
    pub async fn start(&self, t: DateTime<Utc>) {
        for host in [Some(PERSONAL), Some(WORK), None] {
            self.engine.ingest(jobs_frame(host, vec![]), t);
            self.engine.ingest(queue_frame(host, vec![]), t);
        }
        self.engine.step_at(t).await;
    }

    pub async fn feed(&self, frame: ServerMsg, now: DateTime<Utc>) {
        self.engine.ingest(frame, now);
        self.engine.step_at(now).await;
    }

    // ── what a device is told ────────────────────────────────────────────────

    pub fn waiting(&self, device: &str, now: DateTime<Utc>) -> (Vec<PushWaitingItem>, u32) {
        match self.engine.waiting_at(device, now) {
            ServerMsg::PushWaiting { items, badge } => (items, badge),
            other => panic!("expected PushWaiting, got {other:?}"),
        }
    }

    pub fn detail(&self, device: &str, item_ref: &str, now: DateTime<Utc>) -> DetailView {
        let msg = self.engine.detail_at(device, item_ref, now);
        let json = serde_json::to_value(&msg).unwrap();
        match msg {
            ServerMsg::PushDetail {
                item_ref,
                waiting,
                text,
                host,
                tag,
                may_answer,
                request_id,
                ended,
            } => DetailView {
                item_ref,
                waiting,
                text,
                host,
                tag,
                may_answer,
                request_id,
                ended,
                json,
            },
            other => panic!("expected PushDetail, got {other:?}"),
        }
    }

    /// The item of `request_id` in `device`'s list now, if there is one.
    pub fn item_for(
        &self,
        device: &str,
        request_id: &str,
        now: DateTime<Utc>,
    ) -> Option<PushWaitingItem> {
        self.waiting(device, now)
            .0
            .into_iter()
            .find(|i| i.request_id.as_deref() == Some(request_id))
    }

    /// The item of the approval session `tag` on `host` for `device`: the one approval
    /// item of that host the device is listed.
    pub fn approval_item(&self, device: &str, now: DateTime<Utc>) -> Option<PushWaitingItem> {
        self.waiting(device, now)
            .0
            .into_iter()
            .find(|i| i.kind == nostromo::push::wire::PushKind::Approval)
    }

    // ── what reached Apple, and what is on disk ──────────────────────────────

    pub fn posts(&self) -> Vec<Value> {
        self.transport
            .sent()
            .iter()
            .map(|r| serde_json::to_value(r).expect("a JSON body"))
            .collect()
    }

    pub fn state_files(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        if let Ok(dir) = std::fs::read_dir(self.state_dir()) {
            for entry in dir.flatten() {
                if let Ok(text) = std::fs::read_to_string(entry.path()) {
                    out.push((entry.file_name().to_string_lossy().to_string(), text));
                }
            }
        }
        out
    }
}

/// A `push_detail` reply, with the JSON a phone reads.
#[derive(Debug)]
pub struct DetailView {
    pub item_ref: String,
    pub waiting: bool,
    pub text: Option<String>,
    pub host: Option<String>,
    pub tag: Option<String>,
    pub may_answer: bool,
    pub request_id: Option<String>,
    pub ended: Option<PushEnded>,
    pub json: Value,
}

pub fn approvals() -> PushCapabilities {
    PushCapabilities {
        approvals: true,
        ..Default::default()
    }
}

// ── frames ───────────────────────────────────────────────────────────────────

/// A UUID-shaped request id, so each test names its own.
pub fn req(n: u32) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
}

pub fn awaiting_job(suffix: &str, paused_at: DateTime<Utc>) -> MotherJob {
    serde_json::from_value(json!({
        "id": format!("20261126T100000Z-{suffix}"),
        "state": "awaiting",
        "paused_reason": "user",
        "paused_at": paused_at.to_rfc3339(),
    }))
    .unwrap()
}

pub fn jobs_frame(host: Option<&str>, jobs: Vec<MotherJob>) -> ServerMsg {
    ServerMsg::MotherJobs {
        jobs,
        host: host.map(str::to_string),
    }
}

pub fn requested_pr(repo: &str, number: u64) -> PrQueueItem {
    PrQueueItem {
        repo: repo.into(),
        number,
        title: "a pull request".into(),
        author: "someone".into(),
        bucket: "requested".into(),
        url: "https://github.com/someone/repo/pull/1".into(),
        changed_lines: Some(10),
        ..Default::default()
    }
}

pub fn queue_frame(host: Option<&str>, queue: Vec<PrQueueItem>) -> ServerMsg {
    ServerMsg::PerriState {
        tag: "f-00000000".into(),
        queue,
        current: None,
        jira_site: None,
        host: host.map(str::to_string),
        queue_unfetched: false,
        queue_stale: false,
        queue_hidden: vec![],
        curation: None,
    }
}

/// An open decision as a host frames it, and the facts the host stamped on it.
#[derive(Clone)]
pub struct Ask {
    pub host: Option<String>,
    pub id: String,
    pub devices_may_answer: bool,
    pub stays_on_host: Option<DecisionStay>,
    pub agent: Option<AgentClass>,
    pub deadline: Option<DateTime<Utc>>,
    pub presence: Option<Presence>,
    pub prompt: String,
    pub detail: Option<String>,
    pub label: String,
    pub choice_detail: Option<String>,
    pub tag: String,
}

impl Ask {
    /// A decision on `host` (`None` is the primary) that devices may answer.
    pub fn new(host: Option<&str>, id: &str) -> Self {
        Ask {
            host: host.map(str::to_string),
            id: id.to_string(),
            devices_may_answer: true,
            stays_on_host: None,
            agent: Some(AgentClass::Claudia),
            deadline: None,
            presence: None,
            prompt: "Which way?".into(),
            detail: None,
            label: "Left".into(),
            choice_detail: None,
            tag: "claudia-1".into(),
        }
    }
    pub fn may_answer(mut self, yes: bool) -> Self {
        self.devices_may_answer = yes;
        self
    }
    pub fn stays(mut self, why: DecisionStay) -> Self {
        self.stays_on_host = Some(why);
        self
    }
    pub fn agent(mut self, agent: AgentClass) -> Self {
        self.agent = Some(agent);
        self
    }
    pub fn deadline(mut self, at: DateTime<Utc>) -> Self {
        self.deadline = Some(at);
        self
    }
    pub fn away(mut self) -> Self {
        self.presence = Some(Presence::Away);
        self
    }
    pub fn text(mut self, prompt: &str, detail: &str, label: &str, choice_detail: &str) -> Self {
        self.prompt = prompt.into();
        self.detail = Some(detail.into());
        self.label = label.into();
        self.choice_detail = Some(choice_detail.into());
        self
    }
    pub fn tag(mut self, tag: &str) -> Self {
        self.tag = tag.into();
        self
    }
    pub fn frame(&self) -> ServerMsg {
        ServerMsg::DecisionRequest {
            tag: self.tag.clone(),
            request_id: self.id.clone(),
            prompt: self.prompt.clone(),
            detail: self.detail.clone(),
            choices: vec![
                DecisionChoice {
                    id: "left".into(),
                    label: self.label.clone(),
                    detail: self.choice_detail.clone(),
                    is_default: true,
                },
                DecisionChoice {
                    id: "right".into(),
                    label: self.label.clone(),
                    detail: self.choice_detail.clone(),
                    is_default: false,
                },
            ],
            context_pane_id: None,
            host: self.host.clone(),
            deadline: self.deadline,
            agent_class: self.agent,
            operator_presence: self.presence,
            repo: None,
            repo_owner: None,
            devices_may_answer: self.devices_may_answer,
            stays_on_host: self.stays_on_host,
            you_may_answer: false,
        }
    }
}

pub fn resolved(
    host: Option<&str>,
    id: &str,
    resolution: DecisionResolution,
    by_device: Option<&str>,
) -> ServerMsg {
    ServerMsg::DecisionResolved {
        tag: "claudia-1".into(),
        request_id: id.into(),
        resolution,
        choice_id: matches!(resolution, DecisionResolution::Answered).then(|| "left".into()),
        host: host.map(str::to_string),
        by_device: by_device.map(str::to_string),
    }
}

/// A personal satellite's `approval_pending`, as the primary's engine sees it.
pub fn approval_frame(host: &str, tag: &str, count: u32, agent: AgentClass) -> ServerMsg {
    ServerMsg::ApprovalPending {
        tag: tag.to_string(),
        count,
        host: Some(host.to_string()),
        devices_may_answer: count > 0,
        agent_class: (count > 0).then_some(agent),
        repo: None,
        repo_owner: None,
    }
}
