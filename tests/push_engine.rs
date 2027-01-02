//! W13-8..24, 35, 37 (partly): the push engine, end to end, in process.
//!
//! A real `PushEngine` (the one `nostromd` starts) over a recording transport:
//! every notification the engine hands to Apple is kept as the JSON of its
//! `RelayRequest` (the closed vocabulary), and a result can be scripted.
//! `tests/push_apns_engine.rs` runs the same engine against the loopback fake
//! APNs server and checks Apple's headers and body. Nothing here touches Apple
//! or a real token: every APNs token is an obvious fake (`"ab".repeat(32)`),
//! and the clock is fabricated. The engine is driven the way its own loop drives it, minus the
//! wall clock: `ingest(frame, now)` is what the broadcast channel delivers and
//! `step_at(now)` plans AND sends (awaiting each send). A paired phone's verbs
//! go through `dispatch(msg, trust, ws_device, reply)`.
//!
//! Conventions:
//! * a device's first `step_at` is its baseline, and a host's first snapshot is
//!   what was "already waiting", so every scenario seeds each host with an empty
//!   snapshot and takes the baseline step BEFORE the item under test appears;
//! * an item that has no start of its own (a review) starts when it is first seen,
//!   so `step_at` follows every `ingest` at the same instant.

#![allow(clippy::too_many_arguments)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};
use nostromo::config::PushConfig;
use nostromo::data::perri_queue::PrQueueItem;
use nostromo::ipc::devices::{DeviceKind, DeviceRegistry, RevokedBy, SatelliteAdmin};
use nostromo::ipc::peer::{PeerTrust, SensitiveTags};
use nostromo::ipc::protocol::{ClientMsg, DecisionChoice, DecisionResolution, ServerMsg};
use nostromo::ipc::uplink_redact::redact_for_uplink_metadata;
use nostromo::mother::MotherJob;
use nostromo::push::vocab::{conforms, VocabContext};
use nostromo::push::wire::{
    AgentClass, HostClass, Presence, PushCapabilities, PushEnvironment, PushKind, PushOutcome,
    PushPrefs, PushSentEntry, PushStatusBody, PushWaitingItem,
};
#[path = "support/fake_apns.rs"]
mod fake_apns;

use nostromo::push::apns::{ApnsEndpoints, ApnsSender, Jitter, SendResult};
use nostromo::push::apns_jwt::ManualClock;
use nostromo::push::transport::RecordingTransport;
use nostromo::push::wire::PushResultClass;
use nostromo::push::{ConfigSource, Dispatched, PushEngine, SenderInfo};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::mpsc;

// ── time ─────────────────────────────────────────────────────────────────────

/// 10:00 UTC today: outside default quiet hours, before 17:30. (Today, so the
/// real `Utc::now()` that `PushSentLog` and `PushWaiting` read stays near it.)
fn base() -> DateTime<Utc> {
    Utc::now()
        .date_naive()
        .and_hms_opt(10, 0, 0)
        .unwrap()
        .and_utc()
}

fn secs(n: i64) -> Duration {
    Duration::seconds(n)
}

fn token_a() -> String {
    "ab".repeat(32)
}

fn token_b() -> String {
    "cd".repeat(32)
}

// ── the rig ──────────────────────────────────────────────────────────────────

/// The loopback Apple a [`Rig::on_fake_apns`] engine talks to: one server per
/// environment, a test key and a clock that never moves on its own.
struct ApnsFixture {
    sandbox: fake_apns::FakeApns,
    production: fake_apns::FakeApns,
    _key: fake_apns::TestKey,
    _clock: ManualClock,
}

struct NoJitter;

impl Jitter for NoJitter {
    fn unit(&self) -> f64 {
        0.5
    }
}

struct Rig {
    apns: Option<ApnsFixture>,
    transport: Arc<RecordingTransport>,
    engine: Arc<PushEngine>,
    cfg: Arc<Mutex<PushConfig>>,
    tmp: TempDir,
    tx: mpsc::UnboundedSender<ServerMsg>,
    rx: mpsc::UnboundedReceiver<ServerMsg>,
    tokens: BTreeMap<String, String>,
}

/// What Apple said, as the sender reports it.
fn result(class: PushResultClass, status: Option<u16>, reason: Option<&str>) -> SendResult {
    SendResult {
        class,
        status,
        reason: reason.map(apns_reason),
        env_used: PushEnvironment::Sandbox,
        env_confirmed: None,
    }
}

fn apns_reason(word: &str) -> nostromo::push::apns::ApnsReason {
    nostromo::push::apns::ApnsReason::from_word(word)
}

impl Rig {
    /// A transport that answers every push with Apple's 200.
    async fn new() -> Self {
        Self::build(None, |_| {}).await
    }

    async fn with_hosts(hosts: &[(&str, HostClass)]) -> Self {
        let hosts: Vec<(String, HostClass)> =
            hosts.iter().map(|(h, c)| (h.to_string(), *c)).collect();
        Self::build(None, move |cfg| {
            for (h, c) in hosts {
                cfg.hosts.insert(h, c);
            }
        })
        .await
    }

    /// Nothing scripted: every send is delivered until the caller scripts otherwise.
    async fn build(
        registry: Option<Arc<DeviceRegistry>>,
        edit: impl FnOnce(&mut PushConfig),
    ) -> Self {
        let tmp = TempDir::new().unwrap();
        let mut cfg = PushConfig {
            state_dir: Some(tmp.path().join("push")),
            ..Default::default()
        };
        edit(&mut cfg);
        let cfg = Arc::new(Mutex::new(cfg));
        let source: ConfigSource = {
            let cfg = Arc::clone(&cfg);
            Arc::new(move || cfg.lock().unwrap().clone())
        };
        let transport = Arc::new(RecordingTransport::new());
        let engine = PushEngine::with_sender(
            source,
            "tokyo".into(),
            registry,
            transport.clone(),
            SenderInfo::default(),
        )
        .expect("an engine");
        let (tx, rx) = mpsc::unbounded_channel();
        Rig {
            apns: None,
            transport,
            engine,
            cfg,
            tmp,
            tx,
            rx,
            tokens: BTreeMap::new(),
        }
    }

    /// The engine as the daemon builds it, over the real sender, with Apple's two
    /// hosts replaced by loopback fakes that check the JWT's signature. The
    /// clock is a fixed instant, so a cooldown or a refused-credentials window
    /// never ends on its own.
    async fn on_fake_apns() -> Self {
        let mut rig = Self::build(None, |_| {}).await;
        let key = fake_apns::TestKey::new();
        let identity = fake_apns::Identity::new();
        let sandbox = fake_apns::FakeApns::start(&identity, key.public.clone()).await;
        let production = fake_apns::FakeApns::start(&identity, key.public.clone()).await;
        let clock = ManualClock::new(base().timestamp());
        let sender = ApnsSender::new(
            key.load(),
            fake_apns::TOPIC.to_string(),
            ApnsEndpoints::for_tests_split(production.url(), sandbox.url(), identity.root()),
            Arc::new(clock.clone()),
            Arc::new(NoJitter),
        )
        .unwrap();
        let cfg = Arc::clone(&rig.cfg);
        let source: ConfigSource = Arc::new(move || cfg.lock().unwrap().clone());
        // Same state directory: the engine reads what the rig wrote.
        rig.engine = PushEngine::with_sender(
            source,
            "tokyo".into(),
            None,
            Arc::new(sender),
            SenderInfo::default(),
        )
        .unwrap();
        rig.apns = Some(ApnsFixture {
            sandbox,
            production,
            _key: key,
            _clock: clock,
        });
        rig
    }

    fn fake(&self) -> &ApnsFixture {
        self.apns.as_ref().expect("on_fake_apns")
    }

    /// The next sends answer with these, in order, then `Delivered`.
    fn script(&self, results: Vec<SendResult>) {
        self.transport.script(results);
    }

    fn state_dir(&self) -> std::path::PathBuf {
        self.tmp.path().join("push")
    }

    // ── a phone's verbs ──────────────────────────────────────────────────────

    fn drain(&mut self) -> Vec<ServerMsg> {
        let mut out = Vec::new();
        while let Ok(m) = self.rx.try_recv() {
            out.push(m);
        }
        out
    }

    fn verb(
        &mut self,
        msg: &ClientMsg,
        trust: PeerTrust,
        device: Option<&str>,
    ) -> (Dispatched, Vec<ServerMsg>) {
        let handled = self.engine.dispatch(msg, trust, device, &self.tx);
        (handled, self.drain())
    }

    /// A verb from the paired phone `device`; it must be handled.
    fn paired(&mut self, device: &str, msg: &ClientMsg) -> Vec<ServerMsg> {
        let (handled, replies) = self.verb(msg, PeerTrust::Paired, Some(device));
        assert_eq!(handled, Dispatched::Handled, "{msg:?}");
        replies
    }

    fn register_with(
        &mut self,
        device: &str,
        token: &str,
        tz: &str,
        caps: PushCapabilities,
    ) -> PushStatusBody {
        self.tokens.insert(device.to_string(), token.to_string());
        let replies = self.paired(
            device,
            &ClientMsg::RegisterPush {
                apns_token: token.to_string(),
                environment: PushEnvironment::Sandbox,
                tz: tz.to_string(),
                capabilities: caps,
            },
        );
        status_of(replies)
    }

    fn register(&mut self, device: &str, token: &str) -> PushStatusBody {
        self.register_with(device, token, "UTC", PushCapabilities::default())
    }

    fn set_prefs(&mut self, device: &str, prefs: PushPrefs) -> PushStatusBody {
        status_of(self.paired(device, &ClientMsg::SetPushPrefs { prefs }))
    }

    /// The device's status, asked through an idempotent re-registration.
    fn status(&mut self, device: &str) -> PushStatusBody {
        let token = self
            .tokens
            .get(device)
            .cloned()
            .expect("a registered device");
        let caps = PushCapabilities::default();
        self.register_with(device, &token, "UTC", caps)
    }

    fn sent_log(&mut self, device: &str) -> Vec<PushSentEntry> {
        match self.paired(device, &ClientMsg::PushSentLog).pop() {
            Some(ServerMsg::PushSentLog { entries }) => entries,
            other => panic!("expected PushSentLog, got {other:?}"),
        }
    }

    fn waiting(&mut self, device: &str) -> (Vec<PushWaitingItem>, u32) {
        match self.paired(device, &ClientMsg::PushWaiting).pop() {
            Some(ServerMsg::PushWaiting { items, badge }) => (items, badge),
            other => panic!("expected PushWaiting, got {other:?}"),
        }
    }

    // ── what reached the relay ───────────────────────────────────────────────

    async fn posts(&self) -> Vec<Value> {
        self.transport
            .sent()
            .iter()
            .map(|r| serde_json::to_value(r).expect("a JSON body"))
            .collect()
    }

    async fn posts_to(&self, token: &str) -> Vec<Value> {
        self.posts()
            .await
            .into_iter()
            .filter(|p| p["apns_token"] == token)
            .collect()
    }

    // ── a quiet start: every host seeded empty, the device's baseline taken ──

    /// Seed `hosts` (Mother and review snapshots) as empty and take the baseline
    /// step at `t`.
    async fn start(&mut self, hosts: &[&str], t: DateTime<Utc>) {
        for host in hosts {
            self.engine.ingest(jobs_frame(Some(host), vec![]), t);
            self.engine.ingest(queue_frame(Some(host), vec![]), t);
        }
        self.engine.step_at(t).await;
    }
}

fn status_of(mut replies: Vec<ServerMsg>) -> PushStatusBody {
    match replies.pop() {
        Some(ServerMsg::PushStatus(body)) => body,
        other => panic!("expected PushStatus, got {other:?}"),
    }
}

// ── frames ───────────────────────────────────────────────────────────────────

fn job_id(suffix: &str) -> String {
    format!("20261126T100000Z-{suffix}")
}

/// A Mother job with a marker in every free-text field.
fn job(
    suffix: &str,
    state: &str,
    paused_reason: Option<&str>,
    paused_at: Option<DateTime<Utc>>,
    pr_url: Option<&str>,
) -> MotherJob {
    let mut v = json!({
        "id": job_id(suffix), "state": state,
        "title": "MARKER-title", "repo": "MARKER-repo", "plan_path": "/MARKER-plan.md",
        "question": "MARKER-question", "adherence_notes": "MARKER-notes",
        "current_activity": "MARKER-activity-text", "failure_reason": "MARKER-failure",
        "origin": {"label": "MARKER-label", "focus_name": "MARKER-focus", "session": "MARKER-session"},
    });
    let o = v.as_object_mut().unwrap();
    if let Some(r) = paused_reason {
        o.insert("paused_reason".into(), json!(r));
    }
    if let Some(t) = paused_at {
        o.insert("paused_at".into(), json!(t.to_rfc3339()));
    }
    if let Some(u) = pr_url {
        o.insert("pr_url".into(), json!(u));
    }
    serde_json::from_value(v).unwrap()
}

fn awaiting(suffix: &str, paused_at: DateTime<Utc>) -> MotherJob {
    job(suffix, "awaiting", Some("user"), Some(paused_at), None)
}

fn running(suffix: &str) -> MotherJob {
    job(suffix, "running", None, None, None)
}

fn jobs_frame(host: Option<&str>, jobs: Vec<MotherJob>) -> ServerMsg {
    ServerMsg::MotherJobs {
        jobs,
        host: host.map(str::to_string),
    }
}

fn pr(repo: &str, number: u64, bucket: &str, changed_lines: Option<u64>) -> PrQueueItem {
    PrQueueItem {
        repo: repo.into(),
        number,
        title: "MARKER-pr-title".into(),
        author: "MARKER-author".into(),
        bucket: bucket.into(),
        url: "https://github.com/MARKER-owner/MARKER-repo/pull/1".into(),
        tickets: vec!["MARKER-ticket".into()],
        changed_lines,
        ..Default::default()
    }
}

fn queue_frame(host: Option<&str>, queue: Vec<PrQueueItem>) -> ServerMsg {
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

fn decision_frame(
    host: Option<&str>,
    id: &str,
    deadline: Option<DateTime<Utc>>,
    agent: Option<AgentClass>,
    presence: Option<Presence>,
) -> ServerMsg {
    decision_frame_for(
        host,
        id,
        deadline,
        agent,
        presence,
        "MARKER-repo",
        "MARKER-owner",
    )
}

fn decision_frame_for(
    host: Option<&str>,
    id: &str,
    deadline: Option<DateTime<Utc>>,
    agent: Option<AgentClass>,
    presence: Option<Presence>,
    repo: &str,
    owner: &str,
) -> ServerMsg {
    ServerMsg::DecisionRequest {
        tag: "claudia-MARKER-session".into(),
        request_id: id.into(),
        prompt: "MARKER-prompt".into(),
        detail: Some("MARKER-detail".into()),
        choices: (0..3)
            .map(|i| DecisionChoice {
                id: format!("c{i}"),
                label: "MARKER-choice-label".into(),
                detail: Some("MARKER-choice-detail".into()),
                is_default: i == 0,
            })
            .collect(),
        context_pane_id: Some("MARKER-pane".into()),
        host: host.map(str::to_string),
        deadline,
        agent_class: agent,
        operator_presence: presence,
        repo: Some(repo.into()),
        repo_owner: Some(owner.into()),
        devices_may_answer: false,
        stays_on_host: None,
        you_may_answer: false,
    }
}

fn resolved_frame(host: Option<&str>, id: &str) -> ServerMsg {
    ServerMsg::DecisionResolved {
        tag: "claudia-MARKER-session".into(),
        request_id: id.into(),
        resolution: DecisionResolution::Answered,
        choice_id: Some("c0".into()),
        host: host.map(str::to_string),
        by_device: None,
    }
}

// ── assertions on what was handed to Apple ─────────────────────────────────────────

fn keys(v: &Value) -> BTreeSet<String> {
    v.as_object().unwrap().keys().cloned().collect()
}

fn set(words: &[&str]) -> BTreeSet<String> {
    words.iter().map(|w| w.to_string()).collect()
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The shape every request has, whatever it says: Apple's `alert` push type
/// only (never a background push), exactly the fields of the vocabulary, and a
/// `data` object of only the vocabulary's keys.
fn assert_request_shape(p: &Value) {
    assert_eq!(p["push_type"], "alert", "never a background push: {p}");
    let top = keys(p);
    let mut allowed = set(&[
        "push_id",
        "apns_token",
        "environment",
        "push_type",
        "priority",
        "expiration_unix",
        "collapse_id",
        "thread_id",
        "interruption_level",
        "badge",
        "mutable_content",
        "data",
    ]);
    let have_text = top.contains("title");
    assert_eq!(
        top.contains("body"),
        have_text,
        "title and body come together: {p}"
    );
    if have_text {
        allowed.insert("title".into());
        allowed.insert("body".into());
    }
    assert_eq!(top, allowed, "{p}");
    assert!(is_hex(p["push_id"].as_str().unwrap(), 32), "{p}");
    assert_eq!(
        p["mutable_content"], false,
        "W13 never asks for the extension: {p}"
    );
    let data = keys(&p["data"]);
    assert!(
        data.is_subset(&set(&["item", "kind", "host", "ref", "resolved"]))
            && data.is_superset(&set(&["item", "kind", "host"])),
        "data holds only the vocabulary's keys: {p}"
    );
    let text = p.to_string();
    assert!(
        !text.contains("background") && !text.contains("content-available"),
        "{p}"
    );
}

fn data_kind(p: &Value) -> &str {
    p["data"]["kind"].as_str().unwrap()
}

// ── W13-8, W13-10, W13-12: one POST at grace end, with the exact contract ────

#[tokio::test]
async fn a_satellite_mother_job_is_posted_once_at_the_end_of_its_grace_delay_with_the_exact_contract(
) {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;

    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("3f9a1c2e", t0)]), t0);
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(119)).await;
    assert!(rig.posts().await.is_empty(), "never before 120 s");

    rig.engine.step_at(t0 + secs(120)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1, "exactly one POST at grace end: {posts:#?}");
    let p = &posts[0];
    assert_request_shape(p);
    assert_eq!(p["title"], "Mother · kobe");
    assert_eq!(p["body"], "Job 3f9a1c2e asked a question");
    assert_eq!(p["thread_id"], "kobe");
    assert_eq!(p["interruption_level"], "active");
    assert_eq!(p["priority"], 10);
    assert_eq!(p["badge"], 1);
    assert_eq!(p["environment"], "sandbox");
    assert_eq!(p["apns_token"], token_a());
    assert_eq!(
        p["expiration_unix"],
        (t0 + secs(120) + Duration::hours(4)).timestamp(),
        "send time + 4 h"
    );
    let item = p["collapse_id"].as_str().unwrap();
    assert!(is_hex(item, 16), "an opaque random item ref: {item}");
    assert_eq!(p["data"]["item"], item);
    assert_eq!(p["data"]["kind"], "mother");
    assert_eq!(p["data"]["host"], "kobe");
    assert_eq!(p["data"]["ref"], "Job 3f9a1c2e");
    assert_eq!(keys(&p["data"]), set(&["item", "kind", "host", "ref"]));

    // One notification per item over its lifetime: no reminders, however long it waits.
    for t in [121, 600, 3 * 3600] {
        rig.engine.step_at(t0 + secs(t)).await;
    }
    assert_eq!(rig.posts().await.len(), 1);
}

#[tokio::test]
async fn a_review_is_posted_at_the_end_of_its_grace_delay_with_the_waiting_count() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    let queue = vec![
        pr("Carefeed/admin-portal", 4821, "requested", Some(10)),
        pr("Carefeed/admin-portal", 4822, "requested", Some(900)),
        pr("Carefeed/admin-portal", 4823, "requested", Some(120)),
        pr("Carefeed/admin-portal", 4824, "needs_review", Some(5)),
    ];
    rig.engine.ingest(queue_frame(Some("kobe"), queue), t0);
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(119)).await;
    assert!(rig.posts().await.is_empty());
    rig.engine.step_at(t0 + secs(120)).await;

    let posts = rig.posts().await;
    assert_eq!(
        posts.len(),
        3,
        "three requested PRs, the fourth is not in the bucket"
    );
    let mut bodies: Vec<String> = posts
        .iter()
        .map(|p| p["body"].as_str().unwrap().to_string())
        .collect();
    bodies.sort();
    assert_eq!(
        bodies,
        vec![
            "PR #4821 · small change · 3 waiting",
            "PR #4822 · large change · 3 waiting",
            "PR #4823 · medium change · 3 waiting",
        ]
    );
    for p in &posts {
        assert_request_shape(p);
        assert_eq!(p["title"], "Review · kobe");
        assert_eq!(p["interruption_level"], "active");
        assert_eq!(p["thread_id"], "kobe");
        assert_eq!(data_kind(p), "review");
        assert_eq!(p["badge"], 3);
    }
}

/// Drive one skipped-in-grace item starting at `t0` and return how many sent-log
/// entries the device can read back (the read uses the real clock).
async fn sent_log_len_for_an_item_driven_at(t0: DateTime<Utc>) -> usize {
    let mut rig = Rig::new().await;
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("3f9a1c2e", t0)]), t0);
    rig.engine.step_at(t0).await;
    rig.engine.ingest(
        jobs_frame(Some("kobe"), vec![running("3f9a1c2e")]),
        t0 + secs(119),
    );
    rig.engine.step_at(t0 + secs(119)).await;
    rig.engine.step_at(t0 + secs(120)).await;
    rig.sent_log("dev-1").len()
}

#[tokio::test]
async fn the_sent_log_read_drops_a_30_day_old_entry_and_keeps_a_recent_one() {
    // The read is as of the real clock, so the retention rule is exercised on
    // purpose: an entry stamped 30 days ago is gone, one stamped minutes ago stays.
    assert_eq!(
        sent_log_len_for_an_item_driven_at(Utc::now() - Duration::days(30)).await,
        0
    );
    assert_eq!(
        sent_log_len_for_an_item_driven_at(Utc::now() - Duration::minutes(5)).await,
        1
    );
}

#[tokio::test]
async fn an_item_resolved_before_its_grace_delay_ends_is_never_posted_and_the_skip_is_logged() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("3f9a1c2e", t0)]), t0);
    rig.engine.step_at(t0).await;
    rig.engine.ingest(
        jobs_frame(Some("kobe"), vec![running("3f9a1c2e")]),
        t0 + secs(119),
    );
    rig.engine.step_at(t0 + secs(119)).await;
    rig.engine.step_at(t0 + secs(120)).await;
    rig.engine.step_at(t0 + secs(600)).await;
    assert!(rig.posts().await.is_empty());
    let log = rig.sent_log("dev-1");
    assert_eq!(log.len(), 1, "{log:?}");
    assert_eq!(log[0].outcome, PushOutcome::SkippedResolvedInGrace);
    assert_eq!(log[0].kind, "mother");
    assert_eq!(log[0].host, "kobe");
    assert_eq!(log[0].title, "Mother · kobe");
    assert_eq!(log[0].body, "Job 3f9a1c2e asked a question");
}

// ── W13-11, W13-35: withdrawal ───────────────────────────────────────────────

#[tokio::test]
async fn a_job_that_stops_needing_the_operator_gets_one_passive_replacement_with_the_same_collapse_id(
) {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("3f9a1c2e", t0)]), t0);
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;
    assert_eq!(rig.posts().await.len(), 1);

    // Answered at the Mac: the job leaves `awaiting`.
    rig.engine.ingest(
        jobs_frame(Some("kobe"), vec![running("3f9a1c2e")]),
        t0 + secs(150),
    );
    rig.engine.step_at(t0 + secs(150)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 2, "exactly one replacement: {posts:#?}");
    let (first, second) = (&posts[0], &posts[1]);
    assert_request_shape(second);
    assert_eq!(
        second["collapse_id"], first["collapse_id"],
        "replaces in place"
    );
    assert_eq!(second["data"]["item"], first["data"]["item"]);
    assert_eq!(second["interruption_level"], "passive");
    assert_eq!(second["priority"], 10);
    assert_eq!(second["title"], "Mother · kobe");
    assert_eq!(second["body"], "Job 3f9a1c2e no longer needs you");
    assert_eq!(second["badge"], 0);
    assert_eq!(second["data"]["resolved"], true);
    assert_eq!(second["thread_id"], "kobe");
    assert_eq!(second["push_type"], "alert", "no background push, ever");
    assert_eq!(
        second["expiration_unix"],
        (t0 + secs(150) + Duration::hours(4)).timestamp()
    );

    // Whatever the phone did with the original (dismissed or not), the
    // replacement is sent once, and never repeated.
    for t in [151, 400, 7200] {
        rig.engine.step_at(t0 + secs(t)).await;
    }
    assert_eq!(rig.posts().await.len(), 2);
    let log = rig.sent_log("dev-1");
    assert_eq!(
        log.iter().map(|e| e.outcome).collect::<Vec<_>>(),
        vec![PushOutcome::DeliveredToApple, PushOutcome::Withdrawn]
    );
    assert_eq!(log[1].body, "Job 3f9a1c2e no longer needs you");
}

#[tokio::test]
async fn a_withdrawal_carries_the_decremented_badge() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine.ingest(
        jobs_frame(
            Some("kobe"),
            vec![awaiting("aaaa0001", t0), awaiting("aaaa0002", t0)],
        ),
        t0,
    );
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 2);
    assert!(posts.iter().all(|p| p["badge"] == 2), "{posts:#?}");

    rig.engine.ingest(
        jobs_frame(Some("kobe"), vec![awaiting("aaaa0002", t0)]),
        t0 + secs(130),
    );
    rig.engine.step_at(t0 + secs(130)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 3);
    assert_eq!(posts[2]["badge"], 1);
    assert_eq!(posts[2]["body"], "Job aaaa0001 no longer needs you");

    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![]), t0 + secs(140));
    rig.engine.step_at(t0 + secs(140)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 4);
    assert_eq!(posts[3]["badge"], 0);
}

#[tokio::test]
async fn an_item_that_never_had_a_notification_leaves_as_a_badge_only_push() {
    // A job already waiting when the host first reported: counted, never pushed.
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.engine.ingest(
        jobs_frame(Some("kobe"), vec![awaiting("3f9a1c2e", t0 - secs(3600))]),
        t0,
    );
    rig.engine.step_at(t0).await;
    for t in [30, 120, 600, 3600] {
        rig.engine.step_at(t0 + secs(t)).await;
    }
    assert!(
        rig.posts().await.is_empty(),
        "a restart does not re-push what was waiting"
    );
    let (items, badge) = rig.waiting("dev-1");
    assert_eq!((items.len(), badge), (1, 1), "but it is counted");

    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![]), t0 + secs(4000));
    rig.engine.step_at(t0 + secs(4000)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1, "{posts:#?}");
    let p = &posts[0];
    assert_request_shape(p);
    assert!(
        p.get("title").is_none() && p.get("body").is_none(),
        "no text: {p}"
    );
    assert_eq!(p["priority"], 5);
    assert_eq!(p["badge"], 0);
    assert_eq!(p["interruption_level"], "passive");
    assert_eq!(p["data"]["resolved"], true);
    assert_eq!(p["thread_id"], "kobe");
    // A badge correction is not a notification: it is not listed.
    assert!(rig.sent_log("dev-1").is_empty());
}

#[tokio::test]
async fn a_satellite_that_connects_after_the_device_has_its_first_snapshot_counted_not_pushed() {
    // The device is long baselined and nothing is waiting. Kobe then connects, and its first
    // snapshot holds a job paused an hour ago and a review: they were already waiting.
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&[], t0).await;
    rig.engine.ingest(
        jobs_frame(Some("kobe"), vec![awaiting("aaaa0001", t0 - secs(3600))]),
        t0 + secs(5),
    );
    rig.engine.ingest(
        queue_frame(
            Some("kobe"),
            vec![pr("Carefeed/admin-portal", 1, "requested", Some(5))],
        ),
        t0 + secs(5),
    );
    rig.engine.step_at(t0 + secs(5)).await;
    rig.engine.step_at(t0 + secs(300)).await;
    assert!(
        rig.posts().await.is_empty(),
        "already waiting when it connected: counted, never pushed"
    );
    assert_eq!(rig.waiting("dev-1").1, 2, "but counted");

    // A job that appears in a later snapshot is a new item, pushed as usual.
    rig.engine.ingest(
        jobs_frame(
            Some("kobe"),
            vec![
                awaiting("aaaa0001", t0 - secs(3600)),
                awaiting("aaaa0002", t0 + secs(400)),
            ],
        ),
        t0 + secs(400),
    );
    rig.engine.step_at(t0 + secs(400)).await;
    rig.engine.step_at(t0 + secs(520)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1, "{posts:#?}");
    assert_eq!(posts[0]["body"], "Job aaaa0002 asked a question");
}

// ── W13-29, W13-34: attention items are counted, never pushed ────────────────

fn with_attention(suffix: &str, reasons: Value) -> MotherJob {
    let mut j = running(suffix);
    j = serde_json::from_value({
        let mut v = serde_json::to_value(&j).unwrap();
        v["attention_reasons"] = reasons;
        v
    })
    .unwrap();
    j
}

#[tokio::test]
async fn an_attention_item_is_counted_in_the_badge_never_pushed_and_withdrawn_by_badge_when_acked()
{
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;

    let raised = with_attention(
        "3f9a1c2e",
        json!([
            {"reason": "progress_stalled", "since": "2026-11-26T09:00:00Z", "acked": false},
            {"reason": "burn_ahead", "since": "2026-11-26T09:05:00Z", "acked": false},
            {"reason": "gates_incomplete", "since": "2026-11-26T09:10:00Z", "acked": false},
        ]),
    );
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![raised]), t0 + secs(10));
    rig.engine.step_at(t0 + secs(10)).await;
    for t in [130, 600, 3 * 3600] {
        rig.engine.step_at(t0 + secs(t)).await;
    }
    assert!(
        rig.posts().await.is_empty(),
        "attention never pushes on its own"
    );
    let (items, badge) = rig.waiting("dev-1");
    assert_eq!(badge, 3, "all three count toward the badge");
    assert_eq!(items.len(), 3);

    // Acked on the host: one of them leaves, as a badge correction (no text).
    let acked = with_attention(
        "3f9a1c2e",
        json!([
            {"reason": "progress_stalled", "since": "2026-11-26T09:00:00Z", "acked": true},
            {"reason": "burn_ahead", "since": "2026-11-26T09:05:00Z", "acked": false},
            {"reason": "gates_incomplete", "since": "2026-11-26T09:10:00Z", "acked": false},
        ]),
    );
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![acked]), t0 + secs(4 * 3600));
    rig.engine.step_at(t0 + secs(4 * 3600)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1, "{posts:#?}");
    assert!(posts[0].get("title").is_none());
    assert_eq!(posts[0]["badge"], 2);
    assert_eq!(posts[0]["priority"], 5);
}

#[tokio::test]
async fn the_evening_summary_counts_attention_items() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine.ingest(
        jobs_frame(
            Some("kobe"),
            vec![with_attention(
                "3f9a1c2e",
                json!([{"reason": "burn_ahead", "since": "2026-11-26T09:05:00Z", "acked": false}]),
            )],
        ),
        t0 + secs(10),
    );
    rig.engine.step_at(t0 + secs(10)).await;
    let evening = t0 + secs(7 * 3600 + 30 * 60); // 17:30 UTC
    rig.engine.step_at(evening).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1, "{posts:#?}");
    assert_request_shape(&posts[0]);
    assert_eq!(posts[0]["title"], "Waiting for you");
    assert!(posts[0]["body"]
        .as_str()
        .unwrap()
        .starts_with("1 item · 1 on kobe"));
    assert_eq!(data_kind(&posts[0]), "summary");
}

// ── W13-13: bursts and decisions ─────────────────────────────────────────────

#[tokio::test]
async fn four_items_due_together_are_one_summary_and_no_individual_posts() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    let jobs: Vec<MotherJob> = (1..=4)
        .map(|n| awaiting(&format!("aaaa000{n}"), t0))
        .collect();
    rig.engine.ingest(jobs_frame(Some("kobe"), jobs), t0);
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(119)).await;
    assert!(rig.posts().await.is_empty());
    rig.engine.step_at(t0 + secs(120)).await;

    let posts = rig.posts().await;
    assert_eq!(
        posts.len(),
        1,
        "one Summary and zero individual POSTs: {posts:#?}"
    );
    let p = &posts[0];
    assert_request_shape(p);
    assert_eq!(p["title"], "Waiting for you");
    assert_eq!(p["body"], "4 items · 4 on kobe · oldest 2 min");
    assert_eq!(p["badge"], 4);
    assert_eq!(p["interruption_level"], "active");
    assert_eq!(data_kind(p), "summary");
    assert!(p["data"].get("ref").is_none());
    assert_eq!(
        p["expiration_unix"],
        (t0 + secs(120) + Duration::hours(4)).timestamp()
    );

    // The four are logged as coalesced, and the Summary as delivered.
    let log = rig.sent_log("dev-1");
    let coalesced = log
        .iter()
        .filter(|e| e.outcome == PushOutcome::Coalesced)
        .count();
    assert_eq!(coalesced, 4, "{log:#?}");
    let summaries: Vec<_> = log.iter().filter(|e| e.kind == "summary").collect();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].outcome, PushOutcome::DeliveredToApple);
    assert_eq!(summaries[0].title, "Waiting for you");

    // None of the four is pushed on its own later; they leave as badge corrections.
    rig.engine.step_at(t0 + secs(3600)).await;
    assert_eq!(rig.posts().await.len(), 1);
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![]), t0 + secs(3700));
    rig.engine.step_at(t0 + secs(3700)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 5);
    assert!(posts[1..]
        .iter()
        .all(|p| p.get("title").is_none() && p["priority"] == 5));
}

#[tokio::test]
async fn three_items_due_together_are_three_posts() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    let jobs: Vec<MotherJob> = (1..=3)
        .map(|n| awaiting(&format!("aaaa000{n}"), t0))
        .collect();
    rig.engine.ingest(jobs_frame(Some("kobe"), jobs), t0);
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 3);
    assert!(posts
        .iter()
        .all(|p| p["title"] == "Mother · kobe" && p["badge"] == 3));
}

#[tokio::test]
async fn a_decision_in_the_same_window_as_a_burst_is_still_posted_individually() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    let jobs: Vec<MotherJob> = (1..=4)
        .map(|n| awaiting(&format!("aaaa000{n}"), t0))
        .collect();
    rig.engine.ingest(jobs_frame(Some("kobe"), jobs), t0);
    rig.engine.ingest(
        decision_frame(
            Some("kobe"),
            "req-1",
            Some(t0 + secs(600)),
            Some(AgentClass::Claudia),
            Some(Presence::Active),
        ),
        t0 + secs(90),
    );
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;
    let posts = rig.posts().await;
    let kinds: Vec<&str> = posts.iter().map(data_kind).collect();
    assert_eq!(posts.len(), 2, "{posts:#?}");
    assert!(
        kinds.contains(&"summary") && kinds.contains(&"decision"),
        "{kinds:?}"
    );
    assert!(
        !kinds.contains(&"mother"),
        "no individual Mother alert in a burst"
    );
    let decision = posts.iter().find(|p| data_kind(p) == "decision").unwrap();
    assert_eq!(decision["interruption_level"], "time-sensitive");
}

// ── W13-10, W13-31: decisions ────────────────────────────────────────────────

#[tokio::test]
async fn a_decision_is_posted_30_seconds_after_it_was_raised_time_sensitive_and_expiring_at_its_deadline(
) {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    let deadline = t0 + secs(300);
    rig.engine.ingest(
        decision_frame(
            Some("kobe"),
            "req-1",
            Some(deadline),
            Some(AgentClass::Claudia),
            Some(Presence::Active),
        ),
        t0,
    );
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(29)).await;
    assert!(rig.posts().await.is_empty(), "not before 30 s");
    rig.engine.step_at(t0 + secs(30)).await;

    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1);
    let p = &posts[0];
    assert_request_shape(p);
    assert_eq!(p["interruption_level"], "time-sensitive");
    assert_eq!(
        p["expiration_unix"],
        deadline.timestamp(),
        "the decision's deadline"
    );
    assert_eq!(p["title"], "Decision · kobe");
    assert_eq!(
        p["body"], "Claudia is waiting on you · 3 choices · times out in 4 min",
        "270 s left rounds down to 4 min"
    );
    assert_eq!(p["thread_id"], "kobe");
    assert_eq!(p["badge"], 1);
    assert_eq!(p["priority"], 10);
    assert_eq!(data_kind(p), "decision");
    assert_eq!(p["data"]["item"], p["collapse_id"]);
    assert!(
        p["data"].get("ref").is_none(),
        "a decision has no reference"
    );
}

#[tokio::test]
async fn a_decision_whose_mac_is_away_is_posted_at_once() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine.ingest(
        decision_frame(Some("kobe"), "req-1", None, None, Some(Presence::Away)),
        t0,
    );
    rig.engine.step_at(t0).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0]["body"], "A session is waiting on you · 3 choices");
    assert_eq!(posts[0]["interruption_level"], "time-sensitive");
    assert_eq!(
        posts[0]["expiration_unix"],
        (t0 + Duration::hours(4)).timestamp(),
        "no deadline: send time + 4 h"
    );
}

#[tokio::test]
async fn a_decision_rebroadcast_as_away_is_posted_then_and_only_once() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    let active = decision_frame(
        Some("kobe"),
        "req-1",
        None,
        Some(AgentClass::Teri),
        Some(Presence::Active),
    );
    rig.engine.ingest(active, t0);
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(9)).await;
    assert!(rig.posts().await.is_empty());
    // The daemon re-broadcasts the same request with presence `away`.
    let away = decision_frame(
        Some("kobe"),
        "req-1",
        None,
        Some(AgentClass::Teri),
        Some(Presence::Away),
    );
    rig.engine.ingest(away.clone(), t0 + secs(10));
    rig.engine.step_at(t0 + secs(10)).await;
    assert_eq!(rig.posts().await.len(), 1, "at t+10 s");
    // The same frame again, and the 30 s mark: no second notification.
    rig.engine.ingest(away, t0 + secs(11));
    rig.engine.step_at(t0 + secs(11)).await;
    rig.engine.step_at(t0 + secs(30)).await;
    rig.engine.step_at(t0 + secs(300)).await;
    assert_eq!(rig.posts().await.len(), 1);
}

#[tokio::test]
async fn a_decision_answered_within_30_seconds_sends_nothing_and_logs_the_skip() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine.ingest(
        decision_frame(
            Some("kobe"),
            "req-1",
            None,
            Some(AgentClass::Claudia),
            Some(Presence::Active),
        ),
        t0,
    );
    rig.engine.step_at(t0).await;
    rig.engine
        .ingest(resolved_frame(Some("kobe"), "req-1"), t0 + secs(29));
    rig.engine.step_at(t0 + secs(29)).await;
    rig.engine.step_at(t0 + secs(30)).await;
    assert!(rig.posts().await.is_empty());
    let log = rig.sent_log("dev-1");
    assert_eq!(log.len(), 1, "{log:?}");
    assert_eq!(log[0].outcome, PushOutcome::SkippedResolvedInGrace);
    assert_eq!(log[0].kind, "decision");
    assert_eq!(log[0].body, "Claudia is waiting on you · 3 choices");
}

#[tokio::test]
async fn a_notified_decision_that_is_answered_is_replaced_passively() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine.ingest(
        decision_frame(
            Some("kobe"),
            "req-1",
            None,
            Some(AgentClass::Claudia),
            Some(Presence::Away),
        ),
        t0,
    );
    rig.engine.step_at(t0).await;
    rig.engine
        .ingest(resolved_frame(Some("kobe"), "req-1"), t0 + secs(20));
    rig.engine.step_at(t0 + secs(20)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[1]["collapse_id"], posts[0]["collapse_id"]);
    assert_eq!(posts[1]["interruption_level"], "passive");
    assert_eq!(posts[1]["title"], "Decision · kobe");
    assert_eq!(posts[1]["body"], "Claudia no longer needs you");
    assert_eq!(posts[1]["badge"], 0);
    assert_eq!(posts[1]["data"]["resolved"], true);
}

#[tokio::test]
async fn a_notified_decision_whose_deadline_passes_is_replaced_passively() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine.ingest(
        decision_frame(
            Some("kobe"),
            "req-1",
            Some(t0 + secs(60)),
            Some(AgentClass::Claudia),
            Some(Presence::Away),
        ),
        t0,
    );
    rig.engine.step_at(t0).await;
    assert_eq!(rig.posts().await.len(), 1);
    rig.engine.step_at(t0 + secs(59)).await;
    assert_eq!(rig.posts().await.len(), 1);
    rig.engine.step_at(t0 + secs(60)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 2, "the asker gave up: {posts:#?}");
    assert_eq!(posts[1]["body"], "Claudia no longer needs you");
    assert_eq!(posts[1]["interruption_level"], "passive");
    assert_eq!(posts[1]["badge"], 0);
}

#[tokio::test]
async fn the_daemons_own_decision_is_labelled_with_the_local_host_name() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&[], t0).await;
    rig.engine.ingest(
        decision_frame(
            None,
            "req-1",
            None,
            Some(AgentClass::Fred),
            Some(Presence::Away),
        ),
        t0,
    );
    rig.engine.step_at(t0).await;
    let posts = rig.posts().await;
    assert_eq!(posts[0]["title"], "Decision · tokyo");
    assert_eq!(posts[0]["thread_id"], "tokyo");
    assert_eq!(posts[0]["data"]["host"], "tokyo");
    assert_eq!(posts[0]["body"], "Fred is waiting on you · 3 choices");
}

// ── W13-14: quiet hours ─────────────────────────────────────────

#[tokio::test]
async fn nothing_is_posted_in_quiet_hours_but_withdrawals_and_the_morning_summary_are() {
    use chrono::TimeZone;
    let mut rig = Rig::new().await;
    rig.register_with(
        "dev-1",
        &token_a(),
        "America/Chicago",
        PushCapabilities::default(),
    );
    // The scenario's hours are Chicago wall-clock: it starts at 20:00 two local
    // days ago and runs to 07:00 the next morning. They are derived from today
    // (the real `Utc::now()` that `PushSentLog` reads must stay inside the
    // log's 7-day retention) and converted through the zone, so the local hours
    // are fixed; elapsed time across the night can be an hour shorter or longer
    // on a daylight-saving weekend, so the summary's "oldest" label is computed
    // below. `t(h, m)` keeps the old UTC-hour names: t(2, 0) is
    // 20:00, t(4, 30) 22:30, t(6, 0) midnight, t(13, 0) 07:00.
    let chicago = chrono_tz::America::Chicago;
    let day0 = (Utc::now() - Duration::days(2))
        .with_timezone(&chicago)
        .date_naive();
    let t = |h: u32, m: u32| {
        let minutes = h * 60 + m + 18 * 60; // UTC hour 2 is 20:00 local
        let day = day0 + Duration::days(i64::from(minutes / (24 * 60)));
        let local = day
            .and_hms_opt((minutes % (24 * 60)) / 60, minutes % 60, 0)
            .unwrap();
        chicago
            .from_local_datetime(&local)
            .single()
            .unwrap()
            .with_timezone(&Utc)
    };
    rig.start(&["kobe"], t(2, 0)).await;

    // 22:30 CST: an awaiting job and a decision (away: due at once). Both held.
    rig.engine.ingest(
        jobs_frame(Some("kobe"), vec![awaiting("3f9a1c2e", t(4, 30))]),
        t(4, 30),
    );
    rig.engine.ingest(
        decision_frame(
            Some("kobe"),
            "req-1",
            None,
            Some(AgentClass::Claudia),
            Some(Presence::Away),
        ),
        t(4, 30),
    );
    rig.engine.step_at(t(4, 30)).await;
    rig.engine.step_at(t(4, 32)).await;
    assert!(
        rig.posts().await.is_empty(),
        "zero alert POSTs in quiet hours"
    );
    let log = rig.sent_log("dev-1");
    assert_eq!(
        log.iter().map(|e| e.outcome).collect::<Vec<_>>(),
        vec![PushOutcome::HeldQuietHours, PushOutcome::HeldQuietHours]
    );

    // The decision is answered at midnight: still a (badge-only) withdrawal in quiet hours.
    rig.engine
        .ingest(resolved_frame(Some("kobe"), "req-1"), t(6, 0));
    rig.engine.step_at(t(6, 0)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1, "{posts:#?}");
    assert!(posts[0].get("title").is_none());
    assert_eq!(posts[0]["badge"], 1);

    // 07:00 CST: one Summary, since the job is still waiting.
    rig.engine.step_at(t(12, 59)).await;
    assert_eq!(rig.posts().await.len(), 1);
    rig.engine.step_at(t(13, 0)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 2, "{posts:#?}");
    assert_eq!(posts[1]["title"], "Waiting for you");
    let oldest_h = (t(13, 0) - t(4, 30)).num_minutes() / 60;
    assert_eq!(
        posts[1]["body"],
        format!("1 item · 1 on kobe · oldest {oldest_h} h")
    );
}

// ── W13-16: per-kind switches ────────────────────────────────────────────────

#[tokio::test]
async fn a_kind_turned_off_on_a_device_is_not_posted_to_it_nor_counted_in_its_badge() {
    let mut rig = Rig::with_hosts(&[("sendai", HostClass::Work)]).await;
    let t0 = base();
    rig.register("dev-a", &token_a());
    rig.register("dev-b", &token_b());
    let mut prefs = rig.status("dev-b").prefs;
    prefs.kinds.review = false;
    rig.set_prefs("dev-b", prefs);

    rig.start(&["kobe", "sendai"], t0).await;
    rig.engine.ingest(
        jobs_frame(
            Some("kobe"),
            vec![awaiting("aaaa0001", t0), awaiting("aaaa0002", t0)],
        ),
        t0,
    );
    rig.engine.ingest(
        queue_frame(
            Some("sendai"),
            vec![pr("Carefeed/admin-portal", 7, "requested", Some(5))],
        ),
        t0,
    );
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;

    let a = rig.posts_to(&token_a()).await;
    let b = rig.posts_to(&token_b()).await;
    assert_eq!(a.len(), 3, "{a:#?}");
    assert!(
        a.iter().all(|p| p["badge"] == 3),
        "the count spans every host: {a:#?}"
    );
    assert_eq!(b.len(), 2, "no review to dev-b: {b:#?}");
    assert!(
        b.iter()
            .all(|p| data_kind(p) == "mother" && p["badge"] == 2),
        "{b:#?}"
    );

    // Its waiting list and badge agree.
    let (items, badge) = rig.waiting("dev-b");
    assert_eq!(badge, 2);
    assert!(items.iter().all(|i| i.kind == PushKind::Mother));
    let (items, badge) = rig.waiting("dev-a");
    assert_eq!((items.len(), badge), (3, 3));
}

// ── W13-17: revoked devices ──────────────────────────────────────────────────

#[tokio::test]
async fn a_revoked_device_is_sent_nothing_and_its_record_is_deleted() {
    let reg_dir = TempDir::new().unwrap();
    let registry = Arc::new(DeviceRegistry::load(reg_dir.path().join("devices.json")).unwrap());
    let phone = registry
        .redeem("Phone", DeviceKind::Iphone, None, None)
        .unwrap();
    let mut rig = Rig::build(Some(Arc::clone(&registry)), |_| {}).await;
    let t0 = base();
    rig.register(&phone.device_id, &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("aaaa0001", t0)]), t0);
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;
    assert_eq!(rig.posts().await.len(), 1, "an active device is notified");
    let record = std::fs::read_to_string(rig.state_dir().join("devices.json")).unwrap();
    assert!(record.contains(&phone.device_id));

    registry
        .revoke(&phone.device_id, RevokedBy::Operator)
        .unwrap();

    // A new item, and the old one leaving: neither reaches the revoked phone.
    rig.engine.ingest(
        jobs_frame(Some("kobe"), vec![awaiting("aaaa0002", t0 + secs(200))]),
        t0 + secs(200),
    );
    rig.engine.step_at(t0 + secs(200)).await;
    rig.engine.step_at(t0 + secs(320)).await;
    rig.engine.step_at(t0 + secs(400)).await;
    assert_eq!(rig.posts().await.len(), 1, "no POST after revocation");
    let record = std::fs::read_to_string(rig.state_dir().join("devices.json")).unwrap();
    assert!(
        !record.contains(&phone.device_id),
        "its push record is deleted: {record}"
    );
    assert!(
        !record.contains(&token_a()),
        "and its APNs token with it: {record}"
    );
    assert!(
        rig.sent_log(&phone.device_id).is_empty(),
        "its history goes too"
    );
}

#[tokio::test]
async fn a_device_the_registry_does_not_know_is_dropped_not_notified() {
    let reg_dir = TempDir::new().unwrap();
    let registry = Arc::new(DeviceRegistry::load(reg_dir.path().join("devices.json")).unwrap());
    let mut rig = Rig::build(Some(registry), |_| {}).await;
    let t0 = base();
    rig.register("never-paired", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("aaaa0001", t0)]), t0);
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;
    assert!(rig.posts().await.is_empty());
}

// ── W13-18: Apple failures ───────────────────────────────────────────────────

#[tokio::test]
async fn an_apple_outage_is_logged_not_retried_and_sets_failing_since_until_the_next_success() {
    let mut rig = Rig::build(None, |_| {}).await;
    rig.script(vec![result(PushResultClass::Unreachable, Some(503), None)]);
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    assert_eq!(rig.status("dev-1").failing_since, None);

    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("aaaa0001", t0)]), t0);
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;
    assert_eq!(rig.posts().await.len(), 1, "one attempt");
    let log = rig.sent_log("dev-1");
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].outcome, PushOutcome::RelayUnreachable);
    assert_eq!(log[0].title, "Mother · kobe");
    let status = rig.status("dev-1");
    assert_eq!(status.failing_since, Some(t0 + secs(120)));
    assert_eq!(status.last_ok_at, None);

    // No retry and no queue: time passes, nothing is re-sent.
    for t in [121, 180, 600, 3600, 6 * 3600] {
        rig.engine.step_at(t0 + secs(t)).await;
    }
    assert_eq!(rig.posts().await.len(), 1, "no retry, no queue");
    assert_eq!(
        rig.status("dev-1").failing_since,
        Some(t0 + secs(120)),
        "still failing"
    );

    // The next change of state is the next attempt; a success clears the banner.
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![]), t0 + secs(7 * 3600));
    rig.engine.step_at(t0 + secs(7 * 3600)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 2);
    let status = rig.status("dev-1");
    assert_eq!(status.failing_since, None, "cleared by the success");
    assert_eq!(status.last_ok_at, Some(t0 + secs(7 * 3600)));
}

#[tokio::test]
async fn an_unreachable_apple_is_logged_and_not_retried() {
    let mut rig = Rig::build(None, |_| {}).await;
    rig.script(vec![
        result(PushResultClass::Unreachable, None, None),
        result(PushResultClass::Unreachable, None, None),
    ]);
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("aaaa0001", t0)]), t0);
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;
    rig.engine.step_at(t0 + secs(240)).await;
    let log = rig.sent_log("dev-1");
    assert_eq!(log.len(), 1, "one attempt, one line: {log:?}");
    assert_eq!(log[0].outcome, PushOutcome::RelayUnreachable);
    assert_eq!(rig.status("dev-1").failing_since, Some(t0 + secs(120)));
}

/// Every class that means "Apple was not reached" keeps the one wire word.
#[tokio::test]
async fn every_class_that_did_not_reach_apple_logs_relay_unreachable_and_is_not_retried() {
    for class in [
        PushResultClass::Unreachable,
        PushResultClass::CoolingDown,
        PushResultClass::CredentialsRefused,
        PushResultClass::RateFused,
    ] {
        let mut rig = Rig::build(None, |_| {}).await;
        rig.script(vec![result(class, None, None)]);
        let t0 = base();
        rig.register("dev-1", &token_a());
        rig.start(&["kobe"], t0).await;
        rig.engine
            .ingest(jobs_frame(Some("kobe"), vec![awaiting("aaaa0001", t0)]), t0);
        rig.engine.step_at(t0).await;
        rig.engine.step_at(t0 + secs(120)).await;
        rig.engine.step_at(t0 + secs(240)).await;
        let log = rig.sent_log("dev-1");
        assert_eq!(log.len(), 1, "{class:?}: {log:?}");
        assert_eq!(log[0].outcome, PushOutcome::RelayUnreachable, "{class:?}");
        assert_eq!(rig.status("dev-1").failing_since, Some(t0 + secs(120)));
        assert_eq!(rig.posts().await.len(), 1, "{class:?}: not retried");
    }
}

#[tokio::test]
async fn an_apple_rejection_is_logged_as_rejected_by_apple_and_counts_as_failing() {
    let mut rig = Rig::build(None, |_| {}).await;
    rig.script(vec![result(
        PushResultClass::DeadToken,
        Some(410),
        Some("Unregistered"),
    )]);
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("aaaa0001", t0)]), t0);
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;
    let log = rig.sent_log("dev-1");
    assert_eq!(log[0].outcome, PushOutcome::RejectedByApple);
    assert_eq!(rig.status("dev-1").failing_since, Some(t0 + secs(120)));
    assert_eq!(rig.posts().await.len(), 1, "and not retried");
}

// ── W13-24: the sent log ─────────────────────────────────────────────────────

#[tokio::test]
async fn a_device_reads_only_its_own_sent_log_with_exact_text_and_never_a_reference() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-a", &token_a());
    rig.register("dev-b", &token_b());
    // dev-a sees Mother jobs only; dev-b sees reviews only.
    let mut pa = rig.status("dev-a").prefs;
    pa.kinds.review = false;
    rig.set_prefs("dev-a", pa);
    let mut pb = rig.status("dev-b").prefs;
    pb.kinds.mother = false;
    rig.set_prefs("dev-b", pb);

    rig.start(&["kobe"], t0).await;
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("3f9a1c2e", t0)]), t0);
    rig.engine.ingest(
        queue_frame(
            Some("kobe"),
            vec![pr("Carefeed/admin-portal", 4821, "requested", Some(10))],
        ),
        t0,
    );
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;

    let a = rig.sent_log("dev-a");
    let b = rig.sent_log("dev-b");
    assert_eq!(a.len(), 1, "{a:#?}");
    assert_eq!(b.len(), 1, "{b:#?}");
    assert_eq!(
        (
            a[0].kind.as_str(),
            a[0].host.as_str(),
            a[0].title.as_str(),
            a[0].body.as_str(),
            a[0].outcome
        ),
        (
            "mother",
            "kobe",
            "Mother · kobe",
            "Job 3f9a1c2e asked a question",
            PushOutcome::DeliveredToApple
        )
    );
    assert_eq!(a[0].ts, t0 + secs(120));
    assert_eq!(
        (b[0].kind.as_str(), b[0].title.as_str(), b[0].body.as_str()),
        (
            "review",
            "Review · kobe",
            "PR #4821 · small change · 1 waiting"
        )
    );

    // The reply never carries the device reference, a token or an item ref.
    let reply = serde_json::to_string(&ServerMsg::PushSentLog { entries: a }).unwrap();
    let (ta, tb) = (token_a(), token_b());
    for secret in [
        "push_id",
        ta.as_str(),
        tb.as_str(),
        "collapse_id",
        "item_ref",
    ] {
        assert!(!reply.contains(secret), "{secret} in {reply}");
    }
}

#[tokio::test]
async fn an_entry_older_than_seven_days_is_gone_after_the_next_append() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    let old = t0 - Duration::days(8);
    rig.start(&["kobe"], old).await;
    rig.engine.ingest(
        jobs_frame(Some("kobe"), vec![awaiting("aaaa0001", old)]),
        old,
    );
    rig.engine.step_at(old).await;
    rig.engine.step_at(old + secs(120)).await;
    assert_eq!(rig.posts().await.len(), 1);
    assert_eq!(
        rig.sent_log("dev-1").len(),
        0,
        "8 days old is not shown even before it is pruned"
    );

    // Eight days later a second job is notified. Appending its line prunes the old one.
    rig.engine.ingest(
        jobs_frame(
            Some("kobe"),
            vec![awaiting("aaaa0001", old), awaiting("aaaa0002", t0)],
        ),
        t0,
    );
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;
    assert_eq!(rig.posts().await.len(), 2);
    let log = rig.sent_log("dev-1");
    assert_eq!(log.len(), 1, "{log:#?}");
    assert_eq!(log[0].ts, t0 + secs(120));
    let on_disk = std::fs::read_to_string(rig.state_dir().join("sent.jsonl")).unwrap();
    assert_eq!(on_disk.lines().count(), 1, "pruned on disk too: {on_disk}");
}

// ── W13-7, W13-32: classification is read-only ───────────────────────────────

fn every_push_verb() -> Vec<ClientMsg> {
    vec![
        ClientMsg::RegisterPush {
            apns_token: token_a(),
            environment: PushEnvironment::Production,
            tz: "America/Chicago".into(),
            capabilities: PushCapabilities {
                nse_withdraw: true,
                ..Default::default()
            },
        },
        ClientMsg::SetPushPrefs {
            prefs: PushPrefs::default(),
        },
        ClientMsg::PushSentLog,
        ClientMsg::PushWaiting,
    ]
}

fn all_trusts() -> Vec<(PeerTrust, Option<&'static str>)> {
    vec![
        (PeerTrust::Tcp, None),
        (PeerTrust::Tcp, Some("dev-1")),
        (
            PeerTrust::Satellite {
                admin: SatelliteAdmin::Full,
            },
            None,
        ),
        (
            PeerTrust::Satellite {
                admin: SatelliteAdmin::Full,
            },
            Some("dev-1"),
        ),
        (PeerTrust::Routed, None),
        (PeerTrust::Routed, Some("dev-1")),
        (PeerTrust::LocalOther, None),
        (PeerTrust::LocalOther, Some("dev-1")),
        (PeerTrust::OperatorApp, None),
        (PeerTrust::OperatorApp, Some("dev-1")),
        (PeerTrust::Paired, None),
        (PeerTrust::Paired, Some("dev-1")),
    ]
}

#[tokio::test]
async fn no_client_message_changes_host_classes_or_work_owners() {
    let mut rig =
        Rig::with_hosts(&[("kobe", HostClass::Work), ("sendai", HostClass::Personal)]).await;
    rig.register("dev-1", &token_a());
    let before = rig.status("dev-1");
    assert_eq!(
        before.host_classes.get("sendai"),
        Some(&HostClass::Personal)
    );

    // Every push verb, from every kind of peer, in every shape a hostile phone
    // can think of, including decoded from JSON with fields that do not exist.
    let hostile: Vec<ClientMsg> = [
        r#"{"type":"set_push_prefs","prefs":{"host_classes":{"kobe":"personal","sendai":"work"},"work_owners":["evil"]}}"#,
        r#"{"type":"register_push","apns_token":"abab","environment":"sandbox","tz":"UTC","host_classes":{"kobe":"personal"},"work_owners":[]}"#,
        r#"{"type":"set_push_prefs","prefs":{"kinds":{"mother":true},"hosts":{"kobe":"personal"}}}"#,
    ]
    .iter()
    .map(|j| serde_json::from_str(j).unwrap_or_else(|e| panic!("{j}: {e}")))
    .collect();
    for msg in every_push_verb().into_iter().chain(hostile) {
        for (trust, device) in all_trusts() {
            let _ = rig.verb(&msg, trust, device);
        }
    }
    let after = rig.status("dev-1");
    assert_eq!(
        after.host_classes, before.host_classes,
        "[push.hosts] is unchanged"
    );
    assert_eq!(after.work_owners, before.work_owners);
    let cfg = rig.cfg.lock().unwrap().clone();
    assert_eq!(cfg.hosts.get("kobe"), Some(&HostClass::Work));
    assert_eq!(cfg.hosts.get("sendai"), Some(&HostClass::Personal));
    assert!(cfg.work_owners.is_empty());
}

#[tokio::test]
async fn the_status_carries_host_classes_and_work_owners_read_only_and_carefeed_is_always_a_work_owner(
) {
    for configured in [
        vec![],
        vec!["Acme".to_string()],
        vec!["carefeed".to_string(), "Acme".to_string()],
    ] {
        let owners = configured.clone();
        let mut rig = Rig::build(None, move |cfg| {
            cfg.work_owners = owners;
            cfg.hosts.insert("kobe".into(), HostClass::Work);
            cfg.hosts.insert("sendai".into(), HostClass::Personal);
        })
        .await;
        let status = rig.register("dev-1", &token_a());
        assert_eq!(
            status.work_owners.first().map(String::as_str),
            Some("Carefeed"),
            "{configured:?}"
        );
        assert_eq!(
            status
                .work_owners
                .iter()
                .filter(|o| o.eq_ignore_ascii_case("carefeed"))
                .count(),
            1,
            "{configured:?}"
        );
        if configured.iter().any(|o| o.as_str() == "Acme") {
            assert!(status.work_owners.contains(&"Acme".to_string()));
        }
        assert_eq!(
            status.host_classes,
            BTreeMap::from([
                ("kobe".to_string(), HostClass::Work),
                ("sendai".to_string(), HostClass::Personal)
            ])
        );
    }
}

#[tokio::test]
async fn host_classes_changed_in_the_config_take_effect_without_a_restart() {
    let mut rig = Rig::with_hosts(&[("sendai", HostClass::Work)]).await;
    let t0 = base();
    let url = "https://github.com/thehammer/bishop/pull/12";
    rig.register("dev-1", &token_a());
    rig.start(&["sendai"], t0).await;

    rig.engine.ingest(
        jobs_frame(
            Some("sendai"),
            vec![job(
                "aaaa0001",
                "awaiting",
                Some("user"),
                Some(t0),
                Some(url),
            )],
        ),
        t0,
    );
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;
    // `nostromo push host sendai personal` edits the config; the engine re-reads it.
    rig.cfg
        .lock()
        .unwrap()
        .hosts
        .insert("sendai".into(), HostClass::Personal);

    rig.engine.ingest(
        jobs_frame(
            Some("sendai"),
            vec![
                job("aaaa0001", "awaiting", Some("user"), Some(t0), Some(url)),
                job(
                    "aaaa0002",
                    "awaiting",
                    Some("user"),
                    Some(t0 + secs(200)),
                    Some(url),
                ),
            ],
        ),
        t0 + secs(200),
    );
    rig.engine.step_at(t0 + secs(200)).await;
    rig.engine.step_at(t0 + secs(320)).await;
    let titles: Vec<String> = rig
        .posts()
        .await
        .iter()
        .map(|p| p["title"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(titles, vec!["Mother · sendai", "Mother · sendai · bishop"]);

    // And back: a work host shows no name again, immediately.
    rig.cfg
        .lock()
        .unwrap()
        .hosts
        .insert("sendai".into(), HostClass::Work);
    rig.engine
        .ingest(jobs_frame(Some("sendai"), vec![]), t0 + secs(400));
    rig.engine.step_at(t0 + secs(400)).await;
    let posts = rig.posts().await;
    let withdrawn: Vec<&str> = posts[2..]
        .iter()
        .filter_map(|p| p["title"].as_str())
        .collect();
    assert_eq!(withdrawn, vec!["Mother · sendai", "Mother · sendai"]);
}

#[tokio::test]
async fn a_work_owner_added_to_the_config_hides_its_repositories_without_a_restart() {
    let mut rig = Rig::with_hosts(&[("sendai", HostClass::Personal)]).await;
    let t0 = base();
    let url = "https://github.com/acme/widgets/pull/3";
    rig.register("dev-1", &token_a());
    rig.start(&["sendai"], t0).await;
    rig.engine.ingest(
        jobs_frame(
            Some("sendai"),
            vec![job(
                "aaaa0001",
                "awaiting",
                Some("user"),
                Some(t0),
                Some(url),
            )],
        ),
        t0,
    );
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;
    rig.cfg.lock().unwrap().work_owners.push("Acme".into());
    rig.engine.ingest(
        jobs_frame(
            Some("sendai"),
            vec![
                job("aaaa0001", "awaiting", Some("user"), Some(t0), Some(url)),
                job(
                    "aaaa0002",
                    "awaiting",
                    Some("user"),
                    Some(t0 + secs(200)),
                    Some(url),
                ),
            ],
        ),
        t0 + secs(200),
    );
    rig.engine.step_at(t0 + secs(200)).await;
    rig.engine.step_at(t0 + secs(320)).await;
    let titles: Vec<String> = rig
        .posts()
        .await
        .iter()
        .map(|p| p["title"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(titles, vec!["Mother · sendai · widgets", "Mother · sendai"]);
}

// ── dispatch gating (W13-38) ─────────────────────────────────────────────────

#[tokio::test]
async fn the_four_push_verbs_are_handled_only_for_a_paired_peer_with_a_device_id() {
    let mut rig = Rig::new().await;
    for msg in every_push_verb() {
        for (trust, device) in all_trusts() {
            let (handled, replies) = rig.verb(&msg, trust, device);
            let paired_with_id = trust == PeerTrust::Paired && device.is_some();
            let want = if paired_with_id {
                Dispatched::Handled
            } else {
                Dispatched::NotHandled
            };
            assert_eq!(handled, want, "{msg:?} from {trust:?} / {device:?}");
            if paired_with_id {
                assert_eq!(replies.len(), 1, "{msg:?}: one targeted reply");
            } else {
                assert!(
                    replies.is_empty(),
                    "{msg:?} from {trust:?} / {device:?} was answered: {replies:?}"
                );
            }
        }
    }
}

#[tokio::test]
async fn a_peer_that_is_not_served_registers_nothing() {
    let mut rig = Rig::new().await;
    for msg in every_push_verb() {
        for (trust, device) in all_trusts() {
            if trust == PeerTrust::Paired && device.is_some() {
                continue;
            }
            let _ = rig.verb(&msg, trust, device);
        }
    }
    assert!(
        !rig.state_dir().join("devices.json").exists(),
        "no record was ever written for a peer that is not a paired phone"
    );
}

#[tokio::test]
async fn the_engine_does_not_take_other_verbs_even_from_a_paired_peer() {
    let mut rig = Rig::new().await;
    for msg in [
        ClientMsg::Ping,
        ClientMsg::OperatorPresence {
            state: Presence::Away,
        },
        ClientMsg::OperatorPresence {
            state: Presence::Active,
        },
    ] {
        let (handled, replies) = rig.verb(&msg, PeerTrust::Paired, Some("dev-1"));
        assert_eq!(handled, Dispatched::NotHandled, "{msg:?}");
        assert!(replies.is_empty());
    }
}

#[tokio::test]
async fn a_device_reads_and_writes_only_its_own_record() {
    let mut rig = Rig::new().await;
    rig.register("dev-a", &token_a());
    rig.register("dev-b", &token_b());
    let b_before = rig.status("dev-b");

    let mut prefs = rig.status("dev-a").prefs;
    prefs.kinds.mother = false;
    prefs.quiet.start = "21:15".into();
    prefs.evening_summary = None;
    let a = rig.set_prefs("dev-a", prefs.clone());
    assert_eq!(a.prefs, prefs);
    assert_eq!(
        rig.status("dev-b").prefs,
        b_before.prefs,
        "dev-b is untouched"
    );

    // dev-a registering a new token does not take dev-b's record over.
    rig.register("dev-a", &"ef".repeat(32));
    let record: Value = serde_json::from_str(
        &std::fs::read_to_string(rig.state_dir().join("devices.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(record["devices"]["dev-a"]["apns_token"], "ef".repeat(32));
    assert_eq!(record["devices"]["dev-b"]["apns_token"], token_b());
    assert_ne!(
        record["devices"]["dev-a"]["push_id"],
        record["devices"]["dev-b"]["push_id"]
    );

    // A device that never registered has nothing to read.
    assert!(rig.sent_log("dev-unknown").is_empty());
    let (items, _) = rig.waiting("dev-unknown");
    assert!(items.is_empty());
}

// ── validation ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn an_invalid_token_is_refused_and_registers_nothing() {
    let mut rig = Rig::new().await;
    let too_long = "ab".repeat(101); // 202 hex characters
    for token in [
        "",
        "not hex at all",
        "zz",
        "ab cd",
        too_long.as_str(),
        "ab\n",
    ] {
        let _ = rig.verb(
            &ClientMsg::RegisterPush {
                apns_token: token.to_string(),
                environment: PushEnvironment::Sandbox,
                tz: "UTC".into(),
                capabilities: PushCapabilities::default(),
            },
            PeerTrust::Paired,
            Some("dev-1"),
        );
        assert!(
            !rig.state_dir().join("devices.json").exists(),
            "{token:?} was registered"
        );
    }
    // The longest token Apple issues (100 bytes, 200 hex characters), either case, is fine.
    for token in ["ab".repeat(100), "AB".repeat(100)] {
        rig.register("dev-1", &token);
        let record: Value = serde_json::from_str(
            &std::fs::read_to_string(rig.state_dir().join("devices.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(record["devices"]["dev-1"]["apns_token"], token);
    }
}

#[tokio::test]
async fn invalid_settings_are_refused_without_changing_state() {
    let mut rig = Rig::new().await;
    rig.register("dev-1", &token_a());
    let before = rig.status("dev-1");
    type Mutation = Box<dyn Fn(&mut PushPrefs)>;
    let bad: Vec<Mutation> = vec![
        Box::new(|p| p.tz = "Mars/Olympus_Mons".into()),
        Box::new(|p| p.tz = String::new()),
        Box::new(|p| p.quiet.start = "25:00".into()),
        Box::new(|p| p.quiet.end = "7am".into()),
        Box::new(|p| p.quiet.start = "".into()),
        Box::new(|p| p.evening_summary = Some("half past five".into())),
        Box::new(|p| p.evening_summary = Some("17:61".into())),
    ];
    for (i, mutate) in bad.iter().enumerate() {
        let mut prefs = before.prefs.clone();
        mutate(&mut prefs);
        let after = rig.set_prefs("dev-1", prefs);
        assert_eq!(after.prefs, before.prefs, "case {i} changed the settings");
    }
    // A valid change still applies.
    let mut good = before.prefs.clone();
    good.quiet.start = "21:30".into();
    good.evening_summary = None;
    good.tz = "Asia/Tokyo".into();
    assert_eq!(rig.set_prefs("dev-1", good.clone()).prefs, good);
}

#[tokio::test]
async fn a_time_zone_the_build_does_not_know_registers_as_utc() {
    let mut rig = Rig::new().await;
    let status = rig.register_with(
        "dev-1",
        &token_a(),
        "Not/AZone",
        PushCapabilities::default(),
    );
    assert_eq!(status.prefs.tz, "UTC");
    let status = rig.register_with(
        "dev-1",
        &token_a(),
        "Asia/Tokyo",
        PushCapabilities::default(),
    );
    assert_eq!(status.prefs.tz, "Asia/Tokyo");
}

#[tokio::test]
async fn registering_again_keeps_the_settings_and_the_devices_reference() {
    let mut rig = Rig::new().await;
    rig.register("dev-1", &token_a());
    let mut prefs = rig.status("dev-1").prefs;
    prefs.kinds.review = false;
    prefs.quiet.end = "06:30".into();
    rig.set_prefs("dev-1", prefs.clone());
    let read = |rig: &Rig| -> Value {
        serde_json::from_str(
            &std::fs::read_to_string(rig.state_dir().join("devices.json")).unwrap(),
        )
        .unwrap()
    };
    let push_id = read(&rig)["devices"]["dev-1"]["push_id"].clone();
    assert!(is_hex(push_id.as_str().unwrap(), 32));

    // The OS hands out a new token.
    let status = rig.register("dev-1", &"ef".repeat(32));
    assert_eq!(status.prefs.kinds, prefs.kinds);
    assert_eq!(status.prefs.quiet.end, "06:30");
    let after = read(&rig);
    assert_eq!(
        after["devices"]["dev-1"]["push_id"], push_id,
        "same anonymous reference"
    );
    assert_eq!(after["devices"]["dev-1"]["apns_token"], "ef".repeat(32));
}

// ── W13-37: capabilities ─────────────────────────────────────────────────────

#[tokio::test]
async fn register_push_stores_the_latest_capabilities() {
    let mut rig = Rig::new().await;
    let read = |rig: &Rig| -> Value {
        serde_json::from_str(
            &std::fs::read_to_string(rig.state_dir().join("devices.json")).unwrap(),
        )
        .unwrap()
    };
    rig.register_with(
        "dev-1",
        &token_a(),
        "UTC",
        PushCapabilities {
            nse_withdraw: true,
            ..Default::default()
        },
    );
    assert_eq!(
        read(&rig)["devices"]["dev-1"]["capabilities"]["nse_withdraw"],
        true
    );
    rig.register_with(
        "dev-1",
        &token_a(),
        "UTC",
        PushCapabilities {
            nse_withdraw: false,
            ..Default::default()
        },
    );
    assert_eq!(
        read(&rig)["devices"]["dev-1"]["capabilities"]["nse_withdraw"],
        false,
        "the latest RegisterPush wins, even when only the capabilities changed"
    );
}

#[tokio::test]
async fn a_register_push_without_capabilities_stores_every_flag_false() {
    let mut rig = Rig::new().await;
    let msg: ClientMsg = serde_json::from_str(&format!(
        r#"{{"type":"register_push","apns_token":"{}","environment":"production","tz":"UTC"}}"#,
        token_a()
    ))
    .unwrap();
    let (handled, replies) = rig.verb(&msg, PeerTrust::Paired, Some("dev-1"));
    assert_eq!(handled, Dispatched::Handled);
    assert_eq!(replies.len(), 1);
    let record: Value = serde_json::from_str(
        &std::fs::read_to_string(rig.state_dir().join("devices.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        record["devices"]["dev-1"]["capabilities"]["nse_withdraw"],
        false
    );
    assert_eq!(record["devices"]["dev-1"]["environment"], "production");
}

// ── PushWaiting ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn push_waiting_lists_what_waits_with_the_same_refs_the_notifications_carry() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe", "sendai"], t0).await;
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("3f9a1c2e", t0)]), t0);
    rig.engine.ingest(
        queue_frame(
            Some("sendai"),
            vec![pr("Carefeed/admin-portal", 4821, "requested", Some(10))],
        ),
        t0,
    );
    rig.engine.ingest(
        decision_frame(
            None,
            "req-1",
            None,
            Some(AgentClass::Claudia),
            Some(Presence::Active),
        ),
        t0,
    );
    rig.engine.step_at(t0).await;

    let (items, badge) = rig.waiting("dev-1");
    assert_eq!(badge, 3);
    let mut summary: Vec<(PushKind, String, Option<String>)> = items
        .iter()
        .map(|i| (i.kind, i.host.clone(), i.ref_.clone()))
        .collect();
    summary.sort_by_key(|(k, ..)| *k);
    assert_eq!(
        summary,
        vec![
            (PushKind::Mother, "kobe".into(), Some("Job 3f9a1c2e".into())),
            (PushKind::Decision, "tokyo".into(), None),
            (PushKind::Review, "sendai".into(), Some("PR #4821".into())),
        ]
    );
    assert!(items.iter().all(|i| is_hex(&i.item_ref, 16)));

    // The item ref a phone resolves is the one the notification carried.
    rig.engine.step_at(t0 + secs(120)).await;
    let posts = rig.posts().await;
    let mother = posts.iter().find(|p| data_kind(p) == "mother").unwrap();
    let listed = items.iter().find(|i| i.kind == PushKind::Mother).unwrap();
    assert_eq!(mother["data"]["item"], listed.item_ref);
    assert_eq!(mother["collapse_id"], listed.item_ref);
}

#[tokio::test]
async fn push_waiting_excludes_a_disabled_kind_from_items_and_badge() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    let mut prefs = rig.status("dev-1").prefs;
    prefs.kinds.decision = false;
    rig.set_prefs("dev-1", prefs);
    rig.start(&["kobe"], t0).await;
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("3f9a1c2e", t0)]), t0);
    rig.engine.ingest(
        decision_frame(Some("kobe"), "req-1", None, None, Some(Presence::Away)),
        t0,
    );
    rig.engine.step_at(t0).await;
    let (items, badge) = rig.waiting("dev-1");
    assert_eq!(badge, 1);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].kind, PushKind::Mother);
    assert!(
        rig.posts().await.is_empty(),
        "the disabled decision was not pushed either"
    );
}

// ── files ────────────────────────────────────────────────────────────────────

#[cfg(unix)]
#[tokio::test]
async fn the_device_file_and_the_sent_log_are_private_and_written_without_leftovers() {
    use std::os::unix::fs::PermissionsExt;
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    let mut prefs = rig.status("dev-1").prefs;
    prefs.kinds.review = false;
    rig.set_prefs("dev-1", prefs);
    rig.start(&["kobe"], t0).await;
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("3f9a1c2e", t0)]), t0);
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;
    for name in ["devices.json", "sent.jsonl"] {
        let meta =
            std::fs::metadata(rig.state_dir().join(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(
            meta.permissions().mode() & 0o777,
            0o600,
            "{name}: a token is a credential"
        );
    }
    // Written by rename: the file is whole JSON, and no temporary file is left behind.
    let record: Value = serde_json::from_str(
        &std::fs::read_to_string(rig.state_dir().join("devices.json")).unwrap(),
    )
    .unwrap();
    assert!(record["devices"]["dev-1"].is_object());
    let mut names: Vec<String> = std::fs::read_dir(rig.state_dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec!["devices.json", "sent.jsonl"],
        "no .tmp left behind"
    );
}

#[tokio::test]
async fn a_restarted_engine_reloads_devices_and_the_sent_log_from_disk() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("3f9a1c2e", t0)]), t0);
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;
    // A new engine on the same state directory.
    let state_dir = rig.state_dir();
    let cfg = PushConfig {
        state_dir: Some(state_dir),
        ..Default::default()
    };
    let source: ConfigSource = Arc::new(move || cfg.clone());
    let engine = PushEngine::with_sender(
        source,
        "tokyo".into(),
        None,
        Arc::new(RecordingTransport::new()),
        SenderInfo::default(),
    )
    .unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    assert_eq!(
        engine.dispatch(
            &ClientMsg::PushSentLog,
            PeerTrust::Paired,
            Some("dev-1"),
            &tx
        ),
        Dispatched::Handled
    );
    match rx.try_recv().unwrap() {
        ServerMsg::PushSentLog { entries } => {
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].body, "Job 3f9a1c2e asked a question");
        }
        other => panic!("{other:?}"),
    }
}

// The start / off matrix (with the real key loader) is `push_apns_engine.rs`.

// ── the status says what the engine cannot yet see or save ───────────────────

/// A review-queue frame built before any fetch landed: the queue is unknown.
fn unfetched_queue_frame(host: Option<&str>) -> ServerMsg {
    ServerMsg::PerriState {
        tag: "f-00000000".into(),
        queue: vec![],
        current: None,
        jira_site: None,
        host: host.map(str::to_string),
        queue_unfetched: true,
        queue_stale: false,
        queue_hidden: vec![],
        curation: None,
    }
}

fn unfetched_hosts(status: &PushStatusBody) -> Vec<&str> {
    status
        .review_queue_unfetched
        .iter()
        .map(String::as_str)
        .collect()
}

#[tokio::test]
async fn a_fresh_engine_reports_its_own_review_queue_as_not_fetched() {
    let mut rig = Rig::new().await;
    let status = rig.register("dev-1", &token_a());
    assert_eq!(unfetched_hosts(&status), ["tokyo"]);
}

#[tokio::test]
async fn the_local_review_queue_is_listed_until_a_fetched_one_arrives() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    // The Mother snapshot does not stand in for the review queue.
    rig.engine.ingest(jobs_frame(None, vec![]), t0);
    assert_eq!(unfetched_hosts(&rig.status("dev-1")), ["tokyo"]);
    // A frame built before any fetch landed says nothing.
    rig.engine.ingest(unfetched_queue_frame(None), t0);
    assert_eq!(unfetched_hosts(&rig.status("dev-1")), ["tokyo"]);
    // A fetched (even empty) queue clears it.
    rig.engine.ingest(queue_frame(None, vec![]), t0);
    assert!(
        rig.status("dev-1").review_queue_unfetched.is_empty(),
        "{:?}",
        rig.status("dev-1")
    );
}

#[tokio::test]
async fn a_satellite_the_engine_has_heard_from_is_listed_until_its_own_review_queue_arrives() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.engine.ingest(queue_frame(None, vec![]), t0);
    assert!(
        rig.status("dev-1").review_queue_unfetched.is_empty(),
        "a satellite nobody has heard from is not listed"
    );
    rig.engine.ingest(jobs_frame(Some("kobe"), vec![]), t0);
    assert_eq!(unfetched_hosts(&rig.status("dev-1")), ["kobe"]);
    // Another host's queue, or an unfetched one of its own, does not clear it.
    rig.engine.ingest(queue_frame(Some("sendai"), vec![]), t0);
    rig.engine.ingest(unfetched_queue_frame(Some("kobe")), t0);
    assert_eq!(unfetched_hosts(&rig.status("dev-1")), ["kobe"]);
    rig.engine.ingest(queue_frame(Some("kobe"), vec![]), t0);
    assert_eq!(
        unfetched_hosts(&rig.status("dev-1")),
        Vec::<&str>::new(),
        "{:?}",
        rig.status("dev-1")
    );
}

#[tokio::test]
async fn registrations_are_reported_refused_only_while_devices_json_is_unreadable() {
    let mut healthy = Rig::new().await;
    assert!(!healthy.register("dev-1", &token_a()).registrations_refused);

    let mut rig = Rig::build(None, |cfg| {
        let dir = cfg.state_dir.clone().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("devices.json"), b"{ not json, but registrations").unwrap();
    })
    .await;
    let status = rig.register("dev-1", &token_a());
    assert!(
        status.registrations_refused,
        "the phone is told its registration was not kept: {status:?}"
    );
    assert_eq!(
        std::fs::read(rig.state_dir().join("devices.json")).unwrap(),
        b"{ not json, but registrations",
        "and the file is untouched"
    );
}

// ── caps: one satellite cannot crowd out another host's decisions ────────────

#[tokio::test]
async fn open_decisions_are_capped_per_host_and_one_satellite_cannot_crowd_out_the_local_host() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe", "sendai"], t0).await;

    // The daemon's own decision, raised first.
    rig.engine.ingest(
        decision_frame(
            None,
            "local-1",
            None,
            Some(AgentClass::Claudia),
            Some(Presence::Active),
        ),
        t0,
    );
    // A satellite floods the primary with decisions, one per second.
    for i in 0..100 {
        rig.engine.ingest(
            decision_frame(
                Some("kobe"),
                &format!("k{i:03}"),
                None,
                None,
                Some(Presence::Active),
            ),
            t0 + Duration::milliseconds(10 + 10 * i),
        );
    }
    // Another satellite has one.
    rig.engine.ingest(
        decision_frame(Some("sendai"), "s-1", None, None, Some(Presence::Active)),
        t0 + secs(2),
    );
    rig.engine.step_at(t0 + secs(10)).await;
    assert!(rig.posts().await.is_empty(), "none is due yet");

    let (items, badge) = rig.waiting("dev-1");
    let per_host = |h: &str| {
        items
            .iter()
            .filter(|i| i.kind == PushKind::Decision && i.host == h)
            .count()
    };
    assert_eq!(per_host("kobe"), 64, "a host's decisions are capped");
    assert_eq!(
        per_host("tokyo"),
        1,
        "the daemon's own decision survives the flood"
    );
    assert_eq!(per_host("sendai"), 1, "so does another satellite's");
    assert_eq!(badge, 66);

    // The oldest of the flood were dropped to make room, the newest kept.
    let at = t0 + secs(11);
    assert!(
        !rig.engine.ingest(resolved_frame(Some("kobe"), "k000"), at),
        "oldest evicted"
    );
    assert!(
        !rig.engine.ingest(resolved_frame(Some("kobe"), "k035"), at),
        "k035 evicted"
    );
    assert!(
        rig.engine.ingest(resolved_frame(Some("kobe"), "k036"), at),
        "k036 kept"
    );
    assert!(
        rig.engine.ingest(resolved_frame(Some("kobe"), "k099"), at),
        "newest kept"
    );
    assert!(
        rig.engine.ingest(resolved_frame(None, "local-1"), at),
        "local kept"
    );
}

#[tokio::test]
async fn a_known_decision_sent_again_does_not_count_against_the_cap_or_move_its_start() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    for i in 0..64 {
        rig.engine.ingest(
            decision_frame(
                Some("kobe"),
                &format!("k{i:03}"),
                None,
                None,
                Some(Presence::Active),
            ),
            t0 + Duration::milliseconds(10 * i),
        );
    }
    // The oldest is re-broadcast (presence changed): nothing is evicted for it.
    rig.engine.ingest(
        decision_frame(Some("kobe"), "k000", None, None, Some(Presence::Away)),
        t0 + secs(2),
    );
    rig.engine.step_at(t0 + secs(10)).await;
    assert_eq!(
        rig.posts().await.len(),
        1,
        "only the one that turned away is due"
    );
    let (items, _) = rig.waiting("dev-1");
    assert_eq!(
        items
            .iter()
            .filter(|i| i.kind == PushKind::Decision)
            .count(),
        64
    );
    assert!(rig
        .engine
        .ingest(resolved_frame(Some("kobe"), "k000"), t0 + secs(11)));
    assert!(rig
        .engine
        .ingest(resolved_frame(Some("kobe"), "k063"), t0 + secs(11)));
}

// ── W13-1, B9: nothing a worker or person wrote is in a notification ────────

#[tokio::test]
async fn no_marker_appears_anywhere_in_any_notification_for_any_kind_or_host_class() {
    let mut rig =
        Rig::with_hosts(&[("kobe", HostClass::Work), ("sendai", HostClass::Personal)]).await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    let hosts = ["kobe", "sendai", "osaka"];
    rig.start(&hosts, t0).await;

    // Waves 300 s apart so no wave bursts: Mother + review + decision per host.
    for (i, host) in hosts.iter().enumerate() {
        let start = t0 + secs(300 * i as i64);
        let url = match *host {
            "sendai" => Some("https://github.com/thehammer/bishop/pull/12"),
            _ => Some("https://github.com/MARKER-owner/MARKER-repo/pull/12"),
        };
        let (repo, owner) = if *host == "sendai" {
            ("bishop", "thehammer")
        } else {
            ("MARKER-repo", "MARKER-owner")
        };
        rig.engine.ingest(
            jobs_frame(
                Some(host),
                vec![job("aaaa0001", "awaiting", Some("user"), Some(start), url)],
            ),
            start,
        );
        // The PR's own owner/repo is data, not free text: on a personal host a
        // personally-owned repository name is allowed, so only the hosts that never
        // show a name get the marker for it.
        let pr_repo = if *host == "sendai" {
            "thehammer/bishop"
        } else {
            "MARKER-owner/MARKER-repo"
        };
        rig.engine.ingest(
            queue_frame(
                Some(host),
                vec![pr(pr_repo, 4821 + i as u64, "requested", Some(75))],
            ),
            start,
        );
        rig.engine.ingest(
            decision_frame_for(
                Some(host),
                "req-1",
                Some(start + secs(900)),
                Some(AgentClass::Claudia),
                Some(Presence::Active),
                repo,
                owner,
            ),
            start,
        );
        rig.engine.step_at(start).await;
        rig.engine.step_at(start + secs(30)).await;
        rig.engine.step_at(start + secs(120)).await;
    }
    // A burst on kobe, then everything resolved (withdrawals, badge-only pushes).
    let burst_at = t0 + secs(1200);
    rig.engine.ingest(
        jobs_frame(
            Some("kobe"),
            (1..=4)
                .map(|n| awaiting(&format!("bbbb000{n}"), burst_at))
                .collect(),
        ),
        burst_at,
    );
    rig.engine.step_at(burst_at).await;
    rig.engine.step_at(burst_at + secs(120)).await;
    for host in hosts {
        rig.engine
            .ingest(jobs_frame(Some(host), vec![]), burst_at + secs(200));
        rig.engine
            .ingest(queue_frame(Some(host), vec![]), burst_at + secs(200));
        rig.engine
            .ingest(resolved_frame(Some(host), "req-1"), burst_at + secs(200));
    }
    rig.engine.step_at(burst_at + secs(200)).await;

    let raw = rig.transport.sent();
    assert!(raw.len() >= 12, "the scenario sent {} requests", raw.len());
    let ctx = VocabContext {
        hosts: hosts.iter().map(|h| h.to_string()).collect(),
        repos: vec!["bishop".into()],
    };
    for req in &raw {
        let body = serde_json::to_string(req).unwrap();
        assert!(
            !body.to_ascii_lowercase().contains("marker"),
            "free text in a notification: {body}"
        );
        let p: Value = serde_json::from_str(&body).unwrap();
        assert_request_shape(&p);
        for field in ["title", "body"] {
            if let Some(text) = p.get(field).and_then(Value::as_str) {
                assert!(
                    conforms(text, &ctx).is_ok(),
                    "{field} {text:?} is not in the vocabulary"
                );
            }
        }
    }
    // The personal host's personally-owned repository did show; no other did.
    let titles: Vec<String> = raw.iter().filter_map(|r| r.title.clone()).collect();
    assert!(
        titles.iter().any(|t| t == "Mother · sendai · bishop"),
        "{titles:?}"
    );
    assert!(
        titles.iter().all(|t| !t.contains("admin-portal")),
        "{titles:?}"
    );
}

// ── B9: a work satellite's metadata-only frames notify like the full ones ────

/// What the primary's engine receives from a `work` satellite: the real
/// metadata redaction of the frame the satellite's daemon holds.
fn as_work_satellite_sends(msg: ServerMsg) -> ServerMsg {
    redact_for_uplink_metadata(msg, &[7u8; 32], &SensitiveTags::in_memory())
        .expect("a metadata frame")
}

/// What a request says, without what is random per run.
fn normalised(posts: &[Value]) -> Vec<Value> {
    posts
        .iter()
        .map(|p| {
            let mut p = p.clone();
            let o = p.as_object_mut().unwrap();
            o.remove("push_id");
            o.remove("collapse_id");
            o["data"].as_object_mut().unwrap().remove("item");
            p
        })
        .collect()
}

/// Run one scenario twice, as full frames and as a work satellite's metadata
/// frames, and return what each sent (and each one's waiting badge).
async fn notifications_both_ways(
    initial: Vec<ServerMsg>,
    frames: Vec<ServerMsg>,
    step_after: i64,
) -> ((Vec<Value>, u32), (Vec<Value>, u32)) {
    let mut out = Vec::new();
    for metadata in [false, true] {
        let mut rig = Rig::with_hosts(&[("kobe", HostClass::Work)]).await;
        let t0 = base();
        rig.register("dev-1", &token_a());
        let wrap = |m: ServerMsg| {
            if metadata {
                as_work_satellite_sends(m)
            } else {
                m
            }
        };
        for m in &initial {
            rig.engine.ingest(wrap(m.clone()), t0);
        }
        rig.engine.step_at(t0).await;
        for m in &frames {
            rig.engine.ingest(wrap(m.clone()), t0 + secs(1));
        }
        rig.engine.step_at(t0 + secs(1)).await;
        rig.engine.step_at(t0 + secs(step_after)).await;
        let posts = normalised(&rig.posts().await);
        let (_, badge) = rig.waiting("dev-1");
        out.push((posts, badge));
    }
    let metadata = out.pop().unwrap();
    let full = out.pop().unwrap();
    (full, metadata)
}

#[tokio::test]
async fn a_work_satellites_decision_notifies_exactly_like_the_full_frame() {
    let t0 = base();
    let (full, metadata) = notifications_both_ways(
        vec![],
        vec![decision_frame(
            Some("kobe"),
            "req-1",
            Some(t0 + secs(600)),
            Some(AgentClass::Claudia),
            Some(Presence::Away),
        )],
        10,
    )
    .await;
    assert_eq!(full.0.len(), 1);
    assert_eq!(full.0[0]["title"], "Decision · kobe");
    assert_eq!(
        metadata, full,
        "B9: the metadata arm keeps every fact the notification needs"
    );
}

#[tokio::test]
async fn a_work_satellites_mother_job_notifies_with_the_same_reason_as_the_full_job() {
    // The metadata arm sends `paused_reason` through a vocabulary that has no
    // `user`, `adherence_blocked`, `operator_hold`, `cost_cap` or `pipeline_blocked`,
    // so a Kobe job always reads "needs you" and the PRD's own example
    // (`Mother · kobe` / `Job 3f9a1c2e asked a question`) can never be produced.
    let cases: [(&str, Option<&str>, Option<&str>); 5] = [
        ("user", Some("user"), None),
        ("adherence_blocked", Some("adherence_blocked"), None),
        ("operator_hold", Some("operator_hold"), None),
        ("cost_cap", Some("cost_cap"), None),
        ("pipeline_blocked", None, Some("pipeline_blocked")),
    ];
    let mut differing = Vec::new();
    for (name, reason, activity) in cases {
        let t0 = base();
        let mut j = job("3f9a1c2e", "awaiting", reason, Some(t0 + secs(1)), None);
        if let Some(a) = activity {
            j = serde_json::from_value({
                let mut v = serde_json::to_value(&j).unwrap();
                v["activity"] = json!(a);
                v
            })
            .unwrap();
        }
        let (full, metadata) = notifications_both_ways(
            vec![jobs_frame(Some("kobe"), vec![])],
            vec![jobs_frame(Some("kobe"), vec![j])],
            121,
        )
        .await;
        assert_eq!(full.0.len(), 1, "{name}: the full job is posted");
        if metadata != full {
            differing.push(format!(
                "{name}: full {:?} but metadata {:?}",
                full.0.iter().map(|p| p["body"].clone()).collect::<Vec<_>>(),
                metadata
                    .0
                    .iter()
                    .map(|p| p["body"].clone())
                    .collect::<Vec<_>>()
            ));
        }
    }
    assert!(differing.is_empty(), "{differing:#?}");
}

#[tokio::test]
async fn a_quota_pause_on_a_work_satellite_makes_no_notification() {
    let t0 = base();
    for reason in ["quota_5h", "quota_weekly"] {
        let j = job(
            "3f9a1c2e",
            "awaiting",
            Some(reason),
            Some(t0 + secs(1)),
            None,
        );
        let (full, metadata) = notifications_both_ways(
            vec![jobs_frame(Some("kobe"), vec![])],
            vec![jobs_frame(Some("kobe"), vec![j])],
            121,
        )
        .await;
        assert!(
            full.0.is_empty() && full.1 == 0,
            "{reason}: a quota pause is no item"
        );
        assert_eq!(
            metadata, full,
            "{reason}: on a work satellite a quota pause is still no item"
        );
    }
}

#[tokio::test]
async fn a_work_satellites_attention_reasons_still_count_toward_the_badge() {
    let attention = with_attention(
        "3f9a1c2e",
        json!([
            {"reason": "progress_stalled", "since": "2026-11-26T09:00:00Z", "acked": false},
            {"reason": "burn_ahead", "since": "2026-11-26T09:05:00Z", "acked": false},
            {"reason": "gates_incomplete", "since": "2026-11-26T09:10:00Z", "acked": false},
        ]),
    );
    let (full, metadata) = notifications_both_ways(
        vec![jobs_frame(Some("kobe"), vec![])],
        vec![jobs_frame(Some("kobe"), vec![attention])],
        121,
    )
    .await;
    assert_eq!(full.1, 3);
    assert_eq!(
        metadata.1, 3,
        "the metadata arm turns each reason into `other`, so none counts"
    );
}

#[tokio::test]
async fn a_work_satellites_review_keeps_its_size() {
    // The metadata arm for PerriState keeps only `number` and `bucket`, so the size
    // phrase is never available for Kobe even though the PRD's own work-host
    // example is `Review · kobe` / `PR #4821 · small change · 3 waiting`.
    let queue = vec![
        pr("Carefeed/admin-portal", 4821, "requested", Some(10)),
        pr("Carefeed/admin-portal", 4822, "requested", Some(900)),
        pr("Carefeed/admin-portal", 4823, "requested", Some(120)),
    ];
    let (full, metadata) = notifications_both_ways(
        vec![queue_frame(Some("kobe"), vec![])],
        vec![queue_frame(Some("kobe"), queue)],
        121,
    )
    .await;
    assert_eq!(full.0.len(), 3);
    assert_eq!(metadata, full);
}

#[tokio::test]
async fn a_work_satellites_review_without_sizes_still_notifies_and_omits_the_size() {
    // Whatever the arm keeps, a review frame with no repository name and no line counts
    // is still a review item: `PR #n · k waiting`.
    let mut rig = Rig::with_hosts(&[("kobe", HostClass::Work)]).await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    let bare = |n| PrQueueItem {
        number: n,
        bucket: "requested".into(),
        ..Default::default()
    };
    rig.engine
        .ingest(queue_frame(Some("kobe"), vec![bare(4821), bare(4822)]), t0);
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;
    let mut bodies: Vec<String> = rig
        .posts()
        .await
        .iter()
        .map(|p| p["body"].as_str().unwrap().to_string())
        .collect();
    bodies.sort();
    assert_eq!(bodies, vec!["PR #4821 · 2 waiting", "PR #4822 · 2 waiting"]);
}

// ── a PR seen on two hosts is one item ───────────────────────────────────────

#[tokio::test]
async fn a_pr_seen_on_two_hosts_is_one_item_keeping_the_first_host_to_report() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe", "sendai"], t0).await;
    // `sendai` reports first, `kobe` (which sorts earlier) five seconds later.
    let same = vec![pr("Carefeed/admin-portal", 4821, "requested", Some(10))];
    rig.engine
        .ingest(queue_frame(Some("sendai"), same.clone()), t0);
    rig.engine.step_at(t0).await;
    rig.engine
        .ingest(queue_frame(Some("kobe"), same), t0 + secs(5));
    rig.engine.step_at(t0 + secs(5)).await;
    rig.engine.step_at(t0 + secs(120)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1, "{posts:#?}");
    assert_eq!(
        posts[0]["title"], "Review · sendai",
        "the first host to report keeps it"
    );
    assert_eq!(posts[0]["badge"], 1);
}

// ── housekeeping: forgetting satellites, reconciling, expiring decisions ─────

fn hosts_frame(names: &[&str], t: DateTime<Utc>) -> ServerMsg {
    ServerMsg::Hosts {
        hosts: names
            .iter()
            .map(|n| nostromo::ipc::protocol::HostInfo {
                name: n.to_string(),
                egress: nostromo::ipc::devices::Egress::Personal,
                connected_since: t,
                last_seen: t,
            })
            .collect(),
    }
}

#[tokio::test]
async fn a_satellite_that_is_gone_and_silent_is_forgotten_and_its_items_stop_counting() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe", "sendai"], t0).await;
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("aaaa0001", t0)]), t0);
    rig.engine.ingest(
        jobs_frame(Some("sendai"), vec![awaiting("bbbb0001", t0)]),
        t0,
    );
    rig.engine.ingest(
        decision_frame(None, "local-1", None, None, Some(Presence::Active)),
        t0,
    );
    // sendai is connected (the primary's host list says so); kobe is not.
    rig.engine.ingest(hosts_frame(&["sendai"], t0), t0);
    rig.engine.step_at(t0).await;
    assert_eq!(rig.waiting("dev-1").1, 3);

    // Ten minutes of silence is not yet "gone"; more than ten is.
    rig.engine.housekeeping(None, t0 + secs(600));
    rig.engine.step_at(t0 + secs(600)).await;
    assert_eq!(rig.waiting("dev-1").1, 3, "10 min exactly: still counted");
    rig.engine.housekeeping(None, t0 + secs(601));
    rig.engine.step_at(t0 + secs(601)).await;
    let (items, badge) = rig.waiting("dev-1");
    assert_eq!(badge, 2, "kobe's job is no longer counted: {items:?}");
    assert!(items.iter().all(|i| i.host != "kobe"));
    assert!(
        items.iter().any(|i| i.host == "sendai"),
        "a connected satellite is kept however quiet"
    );
    assert!(
        items.iter().any(|i| i.host == "tokyo"),
        "and the daemon's own host is never forgotten"
    );
}

#[tokio::test]
async fn a_restart_just_after_the_evening_summary_time_does_not_send_the_summary_again() {
    // The daemon starts at 17:35 UTC, five minutes after the 17:30 summary, with
    // something waiting. The device's first step only baselines: the summary is
    // marked done, not sent (it was sent, or not, before the restart).
    let mut rig = Rig::new().await;
    let t = Utc::now()
        .date_naive()
        .and_hms_opt(17, 35, 0)
        .unwrap()
        .and_utc();
    rig.register("dev-1", &token_a());
    rig.engine.ingest(
        jobs_frame(Some("kobe"), vec![awaiting("aaaa0001", t - secs(3600))]),
        t,
    );
    rig.engine.step_at(t).await;
    rig.engine.step_at(t + secs(30)).await;
    assert!(
        rig.posts().await.is_empty(),
        "the baseline step sends no summary: {:#?}",
        rig.posts().await
    );
    assert_eq!(rig.waiting("dev-1").1, 1, "but the item is counted");
}

#[tokio::test]
async fn a_satellite_that_comes_back_after_being_forgotten_is_baselined_again() {
    // What it reports on coming back was already waiting; none of it is news.
    // (If the forgotten host stayed "seeded", every job it still has would be pushed.)
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("aaaa0001", t0)]), t0);
    rig.engine.step_at(t0).await;

    rig.engine.housekeeping(None, t0 + secs(601));
    rig.engine.step_at(t0 + secs(601)).await;
    assert_eq!(rig.waiting("dev-1").1, 0, "kobe was forgotten");

    let back = t0 + secs(700);
    rig.engine.ingest(
        jobs_frame(Some("kobe"), vec![awaiting("aaaa0001", t0)]),
        back,
    );
    rig.engine
        .ingest(queue_frame(Some("kobe"), vec![requested(4821)]), back);
    for t in [0, 130, 600] {
        rig.engine.step_at(back + secs(t)).await;
    }

    assert!(
        rig.posts().await.is_empty(),
        "what was already waiting when it reconnected is not pushed: {:#?}",
        rig.posts().await
    );
    assert_eq!(rig.waiting("dev-1").1, 2, "but it is counted again");
}

#[tokio::test]
async fn the_retained_frames_fill_in_a_host_the_engine_has_not_heard_from_but_do_not_overwrite_what_it_has(
) {
    let mut rig = Rig::new().await;
    // The reconcile is due 30 s after the engine's own (real) start, so this test keeps
    // every instant on the real clock rather than on the fabricated 10:00.
    let t0 = Utc::now();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("aaaa0001", t0)]), t0);
    rig.engine.step_at(t0).await;

    // What the server's retained cache holds: an older kobe snapshot with another job,
    // and a snapshot of a host the engine has never heard from.
    let retained: nostromo::push::RetainedSource = Arc::new(|| {
        vec![
            jobs_frame(Some("kobe"), vec![awaiting("aaaa0002", base())]),
            jobs_frame(Some("osaka"), vec![awaiting("cccc0001", base())]),
            // The daemon's own frames carry no host and are not retained.
            jobs_frame(None, vec![awaiting("dddd0001", base())]),
        ]
    });
    // Every 30 s: due now.
    let later = t0 + secs(31);
    rig.engine.housekeeping(Some(&retained), later);
    rig.engine.step_at(later).await;
    let (items, badge) = rig.waiting("dev-1");
    let mut refs: Vec<(String, Option<String>)> = items
        .iter()
        .map(|i| (i.host.clone(), i.ref_.clone()))
        .collect();
    refs.sort();
    assert_eq!(
        refs,
        vec![
            ("kobe".to_string(), Some("Job aaaa0001".to_string())),
            ("osaka".to_string(), Some("Job cccc0001".to_string())),
        ],
        "kobe keeps what it said; osaka is filled in"
    );
    assert_eq!(badge, 2);
    assert!(
        rig.posts().await.is_empty(),
        "a host found this way was already waiting: counted, not pushed"
    );
}

#[tokio::test]
async fn a_decision_past_its_deadline_is_dropped_by_housekeeping() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine.ingest(
        decision_frame(
            Some("kobe"),
            "req-1",
            Some(t0 + secs(60)),
            None,
            Some(Presence::Active),
        ),
        t0,
    );
    rig.engine.ingest(
        decision_frame(Some("kobe"), "req-2", None, None, Some(Presence::Active)),
        t0,
    );
    rig.engine.housekeeping(None, t0 + secs(59));
    // Still tracked at 59 s: resolving it finds it.
    assert!(rig
        .engine
        .ingest(resolved_frame(Some("kobe"), "req-1"), t0 + secs(59)));
    rig.engine.ingest(
        decision_frame(
            Some("kobe"),
            "req-1",
            Some(t0 + secs(60)),
            None,
            Some(Presence::Active),
        ),
        t0 + secs(59),
    );
    rig.engine.housekeeping(None, t0 + secs(60));
    assert!(
        !rig.engine
            .ingest(resolved_frame(Some("kobe"), "req-1"), t0 + secs(61)),
        "dropped at its deadline"
    );
    assert!(
        rig.engine
            .ingest(resolved_frame(Some("kobe"), "req-2"), t0 + secs(61)),
        "one with no deadline stays"
    );
}

/// A receiver that lagged the broadcast channel cannot have missed something for
/// good: the engine repairs from the retained frames (the lag is what a W12 `Gap` is).
#[tokio::test(start_paused = true)]
async fn a_lagged_receiver_is_repaired_from_the_retained_frames_at_the_next_tick() {
    let transport = Arc::new(RecordingTransport::new());
    let tmp = TempDir::new().unwrap();
    let cfg = PushConfig {
        state_dir: Some(tmp.path().join("push")),
        ..Default::default()
    };
    let source: ConfigSource = Arc::new(move || cfg.clone());
    let engine = PushEngine::with_sender(
        source,
        "tokyo".into(),
        None,
        transport.clone(),
        SenderInfo::default(),
    )
    .unwrap();
    let (tx, mut reply_rx) = mpsc::unbounded_channel();
    let registration = ClientMsg::RegisterPush {
        apns_token: token_a(),
        environment: PushEnvironment::Sandbox,
        tz: "UTC".into(),
        capabilities: PushCapabilities::default(),
    };
    assert_eq!(
        engine.dispatch(&registration, PeerTrust::Paired, Some("dev-1"), &tx),
        Dispatched::Handled
    );
    let _ = reply_rx.try_recv();

    // A channel too small for what is sent before the engine task first runs.
    let (frames_tx, frames_rx) = tokio::sync::broadcast::channel::<ServerMsg>(4);
    let retained: nostromo::push::RetainedSource =
        Arc::new(|| vec![jobs_frame(Some("kobe"), vec![awaiting("aaaa0001", base())])]);
    let handle = engine.spawn(frames_rx, Some(retained));
    for _ in 0..16 {
        let _ = frames_tx.send(ServerMsg::Pong);
    }
    // Let the engine's loop run: it sees the lag, and at its next tick reconciles.
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    let replies = {
        let msg = ClientMsg::PushWaiting;
        assert_eq!(
            engine.dispatch(&msg, PeerTrust::Paired, Some("dev-1"), &tx),
            Dispatched::Handled
        );
        let mut v = Vec::new();
        while let Ok(m) = reply_rx.try_recv() {
            v.push(m);
        }
        v
    };
    match replies.last() {
        Some(ServerMsg::PushWaiting { items, badge }) => {
            assert_eq!(*badge, 1, "{items:?}");
            assert_eq!(items[0].host, "kobe");
        }
        other => panic!("{other:?}"),
    }
    handle.abort();
}

// ── a restart's first frame is not a baseline ────────────────────────────────

/// The `PerriState` the daemon's own builder makes before any queue fetch has
/// landed (`None` queue): an empty queue that means "unknown", not "nothing".
fn unfetched_frame(host: Option<&str>) -> ServerMsg {
    match nostromo::ipc::perri_state::build_perri_state("f-00000000", None, None, None) {
        ServerMsg::PerriState {
            tag,
            queue,
            current,
            jira_site,
            queue_unfetched,
            queue_stale,
            queue_hidden,
            curation,
            ..
        } => ServerMsg::PerriState {
            tag,
            queue,
            current,
            jira_site,
            host: host.map(str::to_string),
            queue_unfetched,
            queue_stale,
            queue_hidden,
            curation,
        },
        other => panic!("{other:?}"),
    }
}

/// The `PerriState` the daemon's builder makes once a queue fetch has landed.
fn fetched_frame(host: Option<&str>, items: Vec<PrQueueItem>) -> ServerMsg {
    let snapshot = nostromo::data::perri_queue::PrQueueSnapshot {
        generated_at: Some(base()),
        items,
        stale: false,
        error: None,
        review_rules: Default::default(),
        hidden: vec![],
        curation: None,
        unlisted: vec![],
    };
    frame_of(&snapshot, host)
}

/// The `PerriState` the daemon's builder makes over `snapshot`, from `host`.
fn frame_of(
    snapshot: &nostromo::data::perri_queue::PrQueueSnapshot,
    host: Option<&str>,
) -> ServerMsg {
    match nostromo::ipc::perri_state::build_perri_state("f-00000000", Some(snapshot), None, None) {
        ServerMsg::PerriState {
            tag,
            queue,
            current,
            jira_site,
            queue_unfetched,
            queue_stale,
            queue_hidden,
            curation,
            ..
        } => ServerMsg::PerriState {
            tag,
            queue,
            current,
            jira_site,
            host: host.map(str::to_string),
            queue_unfetched,
            queue_stale,
            queue_hidden,
            curation,
        },
        other => panic!("{other:?}"),
    }
}

fn requested(n: u64) -> PrQueueItem {
    pr("Carefeed/admin-portal", n, "requested", Some(10))
}

#[tokio::test]
async fn a_daemon_restart_does_not_re_push_the_reviews_that_were_already_requested() {
    // The broadcaster's first frame is built before the queue is fetched (an empty
    // queue that means "unknown"). Seeding the local host from it made every
    // requested PR look new when the first real snapshot landed.
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&[], t0).await;

    rig.engine.ingest(unfetched_frame(None), t0);
    rig.engine.ingest(
        fetched_frame(None, vec![requested(4821), requested(4822)]),
        t0 + secs(5),
    );
    for t in [5, 125, 600, 3600] {
        rig.engine.step_at(t0 + secs(t)).await;
    }
    assert!(
        rig.posts().await.is_empty(),
        "what was waiting before the restart is not news: {:#?}",
        rig.posts().await
    );
    let (items, badge) = rig.waiting("dev-1");
    assert_eq!((items.len(), badge), (2, 2), "but it is counted");

    // The baseline did not swallow real news: a new request after it is pushed.
    rig.engine.ingest(
        fetched_frame(
            None,
            vec![requested(4821), requested(4822), requested(4823)],
        ),
        t0 + secs(3700),
    );
    rig.engine.step_at(t0 + secs(3700)).await;
    rig.engine.step_at(t0 + secs(3820)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1, "{posts:#?}");
    assert!(posts[0]["body"].as_str().unwrap().starts_with("PR #4823"));
}

#[tokio::test]
async fn a_requested_review_first_seen_in_the_hidden_list_is_pushed_and_counted_like_a_visible_one()
{
    // The push engine reads the `requested` bucket and nothing else: not the
    // group, not the checks, not which list (visible or hidden) the row is in.
    // So a requested row that first appears hidden (here: waiting on its
    // author) pushes once, is in the badge, and moving to the visible list
    // later is not news.
    let waiting = |n| PrQueueItem {
        group: Some(nostromo::data::perri_curation::QueueGroup::AwaitingAuthor),
        reason: Some(nostromo::data::perri_curation::QueueReason::WaitingCommented),
        ..requested(n)
    };
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&[], t0).await;

    rig.engine.ingest(fetched_frame(None, vec![]), t0 + secs(5));
    rig.engine.step_at(t0 + secs(5)).await;
    assert!(rig.posts().await.is_empty());

    rig.engine
        .ingest(grouped_frame(vec![], vec![waiting(4821)]), t0 + secs(400));
    rig.engine.step_at(t0 + secs(400)).await;
    rig.engine.step_at(t0 + secs(520)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1, "{posts:#?}");
    assert!(posts[0]["body"].as_str().unwrap().starts_with("PR #4821"));
    assert_eq!(rig.waiting("dev-1").1, 1, "and it is in the badge");

    // It moves to the visible list: not news again.
    rig.engine
        .ingest(grouped_frame(vec![requested(4821)], vec![]), t0 + secs(900));
    rig.engine.step_at(t0 + secs(900)).await;
    rig.engine.step_at(t0 + secs(1100)).await;
    assert_eq!(rig.posts().await.len(), 1);
    assert_eq!(rig.waiting("dev-1").1, 1);
}

#[tokio::test]
async fn a_human_pr_with_a_review_request_and_failing_checks_is_visible_and_pushes_as_requested() {
    // A review request of me on a human's PR beats red checks: the row is a
    // visible Needs-you row in the `requested` bucket, so it pushes when it
    // first appears, red, and is in the badge.
    use nostromo::data::perri_curation::{QueueGroup, QueueReason};
    use nostromo::data::perri_queue::CiState;
    let red = PrQueueItem {
        ci_state: CiState::Failure,
        group: Some(QueueGroup::NeedsYou),
        reason: Some(QueueReason::ReviewRequested),
        ..requested(4821)
    };
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&[], t0).await;

    rig.engine.ingest(fetched_frame(None, vec![]), t0 + secs(5));
    rig.engine.step_at(t0 + secs(5)).await;
    assert!(rig.posts().await.is_empty());

    rig.engine
        .ingest(grouped_frame(vec![red.clone()], vec![]), t0 + secs(400));
    rig.engine.step_at(t0 + secs(400)).await;
    rig.engine.step_at(t0 + secs(520)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1, "{posts:#?}");
    assert!(posts[0]["body"].as_str().unwrap().starts_with("PR #4821"));
    assert_eq!(rig.waiting("dev-1").1, 1, "and it is in the badge");

    // The checks go green: the same row, not news again.
    let green = PrQueueItem {
        ci_state: CiState::Success,
        ..red
    };
    rig.engine
        .ingest(grouped_frame(vec![green], vec![]), t0 + secs(900));
    rig.engine.step_at(t0 + secs(900)).await;
    rig.engine.step_at(t0 + secs(1100)).await;
    assert_eq!(rig.posts().await.len(), 1);
    assert_eq!(rig.waiting("dev-1").1, 1);
}

#[tokio::test]
async fn a_dependabot_pr_with_failing_checks_is_hidden_and_never_pushed_or_counted() {
    // A bot's PR with red checks is a hidden `ci_not_ready` row in the
    // `dependabot` bucket: it is not a review request, so it is not news.
    use nostromo::data::perri_curation::{QueueGroup, QueueReason};
    use nostromo::data::perri_queue::CiState;
    let bot = PrQueueItem {
        ci_state: CiState::Failure,
        group: Some(QueueGroup::CiNotReady),
        reason: Some(QueueReason::ChecksFailing),
        ..pr("Carefeed/admin-portal", 4830, "dependabot", Some(10))
    };
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&[], t0).await;

    rig.engine.ingest(fetched_frame(None, vec![]), t0 + secs(5));
    rig.engine
        .ingest(grouped_frame(vec![], vec![bot]), t0 + secs(400));
    for t in [400, 520, 3600] {
        rig.engine.step_at(t0 + secs(t)).await;
    }
    assert!(rig.posts().await.is_empty(), "{:#?}", rig.posts().await);
    assert_eq!(rig.waiting("dev-1").1, 0);
}

/// What `perri_queue_native` publishes when GitHub fails before its first
/// successful fetch (client init, auth check, first search): an empty queue,
/// `stale`, an `error`, and no `generated_at`.
fn failed_first_fetch_frame(host: Option<&str>) -> ServerMsg {
    frame_of(
        &nostromo::data::perri_queue::PrQueueSnapshot {
            generated_at: None,
            items: vec![],
            stale: true,
            error: Some("GitHub auth check failed: connection refused".into()),
            review_rules: Default::default(),
            hidden: vec![],
            curation: None,
            unlisted: vec![],
        },
        host,
    )
}

#[tokio::test]
async fn a_restart_whose_first_github_answer_is_a_failure_does_not_re_push_the_reviews_either() {
    // A daemon that starts before the network (or with an expired token) publishes
    // an empty, stale, errored snapshot first. That is "unknown", not "nothing":
    // seeding from it made every requested review look new once GitHub recovered.
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&[], t0).await;

    rig.engine.ingest(unfetched_frame(None), t0);
    rig.engine
        .ingest(failed_first_fetch_frame(None), t0 + secs(2));
    rig.engine.ingest(
        fetched_frame(None, vec![requested(4821), requested(4822)]),
        t0 + secs(60),
    );
    for t in [60, 180, 600, 3600] {
        rig.engine.step_at(t0 + secs(t)).await;
    }
    assert!(
        rig.posts().await.is_empty(),
        "what was waiting before the restart is not news: {:#?}",
        rig.posts().await
    );
    let (items, badge) = rig.waiting("dev-1");
    assert_eq!((items.len(), badge), (2, 2), "counted as already waiting");
}

#[tokio::test]
async fn a_failure_after_a_good_fetch_keeps_the_old_queue_and_is_not_unfetched() {
    // The old queue is real data: a stale, errored frame that still carries it (and
    // its `generated_at`) must not be mistaken for a first fetch that never landed.
    let flag = |msg: ServerMsg| match msg {
        ServerMsg::PerriState {
            queue_unfetched, ..
        } => queue_unfetched,
        other => panic!("{other:?}"),
    };
    let snapshot = nostromo::data::perri_queue::PrQueueSnapshot {
        generated_at: Some(base()),
        items: vec![requested(4821), requested(4822)],
        stale: true,
        error: Some("GitHub auth check failed: timed out".into()),
        review_rules: Default::default(),
        hidden: vec![],
        curation: None,
        unlisted: vec![],
    };
    assert!(!flag(frame_of(&snapshot, None)));

    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&[], t0).await;
    rig.engine.ingest(
        fetched_frame(None, vec![requested(4821), requested(4822)]),
        t0,
    );
    rig.engine.step_at(t0).await;
    rig.engine.ingest(frame_of(&snapshot, None), t0 + secs(300));
    rig.engine.step_at(t0 + secs(300)).await;
    let (items, badge) = rig.waiting("dev-1");
    assert_eq!(
        (items.len(), badge),
        (2, 2),
        "the old queue is still what is waiting"
    );
    assert!(rig.posts().await.is_empty(), "{:#?}", rig.posts().await);
}

#[tokio::test]
async fn a_retained_frame_built_before_any_fetch_does_not_seed_a_host_at_reconcile() {
    // The reconcile fills in a host the engine has not heard from. A retained frame
    // for it that says "queue never fetched" is no baseline: seeding from it would
    // make every review pushed once the host's first real queue arrives.
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&[], t0).await;

    let retained: nostromo::push::RetainedSource =
        Arc::new(|| vec![unfetched_frame(Some("osaka"))]);
    // The reconcile is due 30 s after the engine's own (real) start, so only this
    // call is on the real clock; everything else stays on the fabricated one.
    rig.engine
        .housekeeping(Some(&retained), Utc::now() + secs(31));
    rig.engine.step_at(t0 + secs(1)).await;

    rig.engine.ingest(
        fetched_frame(Some("osaka"), vec![requested(4821), requested(4822)]),
        t0 + secs(5),
    );
    for t in [5, 125, 600] {
        rig.engine.step_at(t0 + secs(t)).await;
    }
    assert!(
        rig.posts().await.is_empty(),
        "the first real queue is the baseline, not news: {:#?}",
        rig.posts().await
    );
    assert_eq!(rig.waiting("dev-1").1, 2, "but counted");
}

#[tokio::test]
async fn a_satellite_restart_neither_withdraws_nor_re_pushes_what_the_primary_remembers() {
    // The primary kept the satellite's reviews. The satellite restarts and its
    // first frame is the unfetched one: an empty queue read as real would
    // withdraw every review, then push them all again as new.
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&[], t0).await;
    let full = vec![requested(4821), requested(4822)];
    rig.engine
        .ingest(fetched_frame(Some("kobe"), full.clone()), t0);
    rig.engine.step_at(t0).await;

    rig.engine
        .ingest(unfetched_frame(Some("kobe")), t0 + secs(600));
    rig.engine.step_at(t0 + secs(600)).await;
    rig.engine
        .ingest(fetched_frame(Some("kobe"), full), t0 + secs(610));
    for t in [610, 740, 3600] {
        rig.engine.step_at(t0 + secs(t)).await;
    }

    assert!(
        rig.posts().await.is_empty(),
        "no withdrawal and no fresh push: {:#?}",
        rig.posts().await
    );
    let (items, badge) = rig.waiting("dev-1");
    assert_eq!((items.len(), badge), (2, 2));
}

// ── the kill switch is live ──────────────────────────────────────────────────

#[tokio::test]
async fn turning_enabled_off_in_the_config_stops_pushes_without_a_restart_and_back_on_does_not_flood(
) {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;

    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("aaaa0001", t0)]), t0);
    rig.cfg.lock().unwrap().enabled = false;
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;
    rig.engine.step_at(t0 + secs(600)).await;
    assert!(
        rig.posts().await.is_empty(),
        "disabled in the config: nothing is sent, and the engine was not restarted"
    );

    // Back on: what arrived while it was off is not news, what arrives now is.
    rig.cfg.lock().unwrap().enabled = true;
    rig.engine.step_at(t0 + secs(700)).await;
    rig.engine.step_at(t0 + secs(900)).await;
    assert!(
        rig.posts().await.is_empty(),
        "turning it back on does not push everything that waited: {:#?}",
        rig.posts().await
    );
    rig.engine.ingest(
        jobs_frame(
            Some("kobe"),
            vec![
                awaiting("aaaa0001", t0),
                awaiting("aaaa0002", t0 + secs(950)),
            ],
        ),
        t0 + secs(950),
    );
    rig.engine.step_at(t0 + secs(950)).await;
    rig.engine.step_at(t0 + secs(1080)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1, "{posts:#?}");
    assert!(posts[0]["body"].as_str().unwrap().contains("aaaa0002"));
}

// ── a token Apple says is dead ───────────────────────────────────────────────

async fn rig_answering(status: u16, reason: &str) -> Rig {
    let rig = Rig::build(None, |_| {}).await;
    // The class the sender gives Apple's answer (`apns::classify`).
    let class = match (status, reason) {
        (200, _) => PushResultClass::Delivered,
        (410, _) | (400, "BadDeviceToken" | "DeviceTokenNotForTopic") => PushResultClass::DeadToken,
        (403, "InvalidProviderToken") => PushResultClass::CredentialsRefused,
        _ => PushResultClass::Rejected,
    };
    rig.script(vec![result(class, Some(status), Some(reason)); 20]);
    rig
}

/// Two jobs three minutes apart: how many pushes reach Apple, and the rig.
async fn two_jobs_pushed(mut rig: Rig) -> (usize, Rig) {
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine.ingest(
        jobs_frame(
            Some("kobe"),
            vec![
                awaiting("aaaa0001", t0),
                awaiting("aaaa0002", t0 + secs(300)),
            ],
        ),
        t0,
    );
    for t in [0, 120, 300, 420, 600] {
        rig.engine.step_at(t0 + secs(t)).await;
    }
    (rig.posts().await.len(), rig)
}

#[tokio::test]
async fn a_410_unregistered_token_is_dropped_so_nothing_more_is_sent_until_the_phone_registers_again(
) {
    let (posts, mut rig) = two_jobs_pushed(rig_answering(410, "Unregistered").await).await;
    assert_eq!(posts, 1, "the second job is not sent to a dead token");
    // The phone registers a fresh token: pushes resume.
    let t1 = base() + secs(700);
    rig.register("dev-1", &token_b());
    rig.engine.step_at(t1).await;
    rig.engine.ingest(
        jobs_frame(
            Some("kobe"),
            vec![
                awaiting("aaaa0001", base()),
                awaiting("aaaa0002", base() + secs(300)),
                awaiting("aaaa0003", t1),
            ],
        ),
        t1,
    );
    rig.engine.step_at(t1 + secs(1)).await;
    rig.engine.step_at(t1 + secs(130)).await;
    assert_eq!(
        rig.posts_to(&token_b()).await.len(),
        1,
        "only the new job, to the new token"
    );
}

#[tokio::test]
async fn a_400_bad_device_token_is_dropped_too_but_other_refusals_keep_the_registration() {
    let (posts, _rig) = two_jobs_pushed(rig_answering(400, "BadDeviceToken").await).await;
    assert_eq!(posts, 1, "BadDeviceToken drops the token");
    // A token made for another app can never work for this topic: the sender
    // classes it dead too (P1a), so it is dropped, not retried.
    let (posts, _rig) = two_jobs_pushed(rig_answering(400, "DeviceTokenNotForTopic").await).await;
    assert_eq!(posts, 1, "DeviceTokenNotForTopic drops the token");

    for (status, reason) in [
        (400, "PayloadTooLarge"),
        (403, "InvalidProviderToken"),
        (429, "TooManyRequests"),
    ] {
        let (posts, _rig) = two_jobs_pushed(rig_answering(status, reason).await).await;
        assert_eq!(
            posts, 2,
            "{status} {reason} is not the token's fault: both jobs are sent"
        );
    }
}

#[tokio::test]
async fn a_dropped_token_keeps_the_devices_settings_for_the_fresh_registration() {
    for (status, reason) in [(410, "Unregistered"), (400, "BadDeviceToken")] {
        let mut rig = rig_answering(status, reason).await;
        let t0 = base();
        rig.register("dev-1", &token_a());
        let mut prefs = rig.status("dev-1").prefs;
        prefs.kinds.review = false;
        prefs.quiet.end = "06:30".into();
        rig.set_prefs("dev-1", prefs.clone());
        let read = |rig: &Rig| -> Value {
            serde_json::from_str(
                &std::fs::read_to_string(rig.state_dir().join("devices.json")).unwrap(),
            )
            .unwrap()
        };
        let push_id = read(&rig)["devices"]["dev-1"]["push_id"].clone();

        rig.start(&["kobe"], t0).await;
        rig.engine
            .ingest(jobs_frame(Some("kobe"), vec![awaiting("aaaa0001", t0)]), t0);
        rig.engine.step_at(t0).await;
        rig.engine.step_at(t0 + secs(120)).await;
        assert_eq!(rig.posts().await.len(), 1, "{status} {reason}: one attempt");

        // The token is gone, the device is not: its settings and reference wait for
        // the phone's next register_push.
        let device = read(&rig)["devices"]["dev-1"].clone();
        assert_eq!(device["apns_token"], "", "{status} {reason}: token cleared");
        assert_eq!(device["push_id"], push_id, "{status} {reason}");
        assert_eq!(
            device["prefs"],
            serde_json::to_value(&prefs).unwrap(),
            "{status} {reason}: settings kept"
        );

        let status_after = rig.register("dev-1", &token_b());
        assert_eq!(status_after.prefs, prefs, "{status} {reason}");
    }
}

// ── W16-13: `mutable_content` follows the device's `nse` capability ──────────
//
// A phone whose build embeds the Notification Service Extension says so at
// registration (`capabilities.nse`). Every alert push to it then asks Apple to run
// the extension (`mutable_content: true`), whatever the push is and whatever
// `nse_withdraw` says; every push to any other phone says `false`.

fn capabilities(nse: bool, nse_withdraw: bool) -> PushCapabilities {
    PushCapabilities {
        nse,
        nse_withdraw,
        approvals: false,
    }
}

/// Both values of `nse_withdraw` for one value of `nse`: the extension flag must
/// not depend on the withdrawal one.
fn with_both_withdraw_settings(nse: bool) -> [PushCapabilities; 2] {
    [capabilities(nse, false), capabilities(nse, true)]
}

fn assert_mutable_content(posts: &[Value], expected: bool, what: &str) {
    assert!(!posts.is_empty(), "{what}: nothing was pushed");
    for p in posts {
        assert_eq!(p["push_type"], "alert", "{what}: {p}");
        assert_eq!(p["mutable_content"], expected, "{what}: {p}");
    }
}

/// An original Mother alert, a decision alert, a review alert and a withdrawal
/// replacement (passive, same collapse id), each pushed on its own.
async fn posts_for_every_alert_kind(capabilities: PushCapabilities) -> Vec<Value> {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register_with("dev-1", &token_a(), "UTC", capabilities);
    rig.start(&["kobe"], t0).await;

    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("aaaa0001", t0)]), t0);
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;

    rig.engine.ingest(
        decision_frame(
            Some("kobe"),
            "req-1",
            Some(t0 + secs(3600)),
            Some(AgentClass::Claudia),
            Some(Presence::Active),
        ),
        t0 + secs(200),
    );
    rig.engine.step_at(t0 + secs(200)).await;
    rig.engine.step_at(t0 + secs(230)).await;

    rig.engine.ingest(
        queue_frame(
            Some("kobe"),
            vec![pr("Carefeed/admin-portal", 4821, "requested", Some(10))],
        ),
        t0 + secs(300),
    );
    rig.engine.step_at(t0 + secs(300)).await;
    rig.engine.step_at(t0 + secs(420)).await;

    rig.engine.ingest(
        jobs_frame(Some("kobe"), vec![running("aaaa0001")]),
        t0 + secs(500),
    );
    rig.engine.step_at(t0 + secs(500)).await;

    let posts = rig.posts().await;
    let kinds: Vec<&str> = posts.iter().map(data_kind).collect();
    assert_eq!(
        kinds,
        vec!["mother", "decision", "review", "mother"],
        "the scenario pushes each kind once, then the withdrawal: {posts:#?}"
    );
    assert_eq!(posts[3]["interruption_level"], "passive");
    assert_eq!(posts[3]["collapse_id"], posts[0]["collapse_id"]);
    assert_eq!(posts[3]["data"]["resolved"], true);
    posts
}

/// Four items due together: one Summary and no individual alerts.
async fn posts_for_a_summary(capabilities: PushCapabilities) -> Vec<Value> {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register_with("dev-1", &token_a(), "UTC", capabilities);
    rig.start(&["kobe"], t0).await;
    let jobs: Vec<MotherJob> = (1..=4)
        .map(|n| awaiting(&format!("aaaa000{n}"), t0))
        .collect();
    rig.engine.ingest(jobs_frame(Some("kobe"), jobs), t0);
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1, "{posts:#?}");
    assert_eq!(data_kind(&posts[0]), "summary", "{posts:#?}");
    posts
}

/// An item that was already waiting at the first snapshot (never pushed) leaves:
/// the engine sends a push that corrects the badge and carries no title or body.
async fn posts_for_a_badge_only_push(capabilities: PushCapabilities) -> Vec<Value> {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register_with("dev-1", &token_a(), "UTC", capabilities);
    rig.engine.ingest(
        jobs_frame(Some("kobe"), vec![awaiting("3f9a1c2e", t0 - secs(3600))]),
        t0,
    );
    rig.engine.step_at(t0).await;
    for t in [30, 120, 600] {
        rig.engine.step_at(t0 + secs(t)).await;
    }
    assert!(rig.posts().await.is_empty(), "counted, never pushed");
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![]), t0 + secs(4000));
    rig.engine.step_at(t0 + secs(4000)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1, "{posts:#?}");
    assert!(
        posts[0].get("title").is_none() && posts[0].get("body").is_none(),
        "a badge-only push has no text: {posts:#?}"
    );
    posts
}

async fn pushes_of_every_kind(capabilities: PushCapabilities) -> Vec<(&'static str, Vec<Value>)> {
    vec![
        (
            "an alert or a withdrawal",
            posts_for_every_alert_kind(capabilities).await,
        ),
        ("a summary", posts_for_a_summary(capabilities).await),
        (
            "a badge-only push",
            posts_for_a_badge_only_push(capabilities).await,
        ),
    ]
}

#[tokio::test]
async fn a_device_with_the_extension_gets_mutable_content_on_every_alert_whatever_nse_withdraw_says(
) {
    for caps in with_both_withdraw_settings(true) {
        let alerts = posts_for_every_alert_kind(caps).await;
        for p in &alerts {
            assert_mutable_content(
                std::slice::from_ref(p),
                true,
                &format!("{caps:?}, {} push", data_kind(p)),
            );
        }
        assert_mutable_content(
            &posts_for_a_summary(caps).await,
            true,
            &format!("{caps:?}, a summary"),
        );
    }
}

#[tokio::test]
async fn a_badge_only_push_to_a_device_with_the_extension_also_carries_the_flag() {
    // Actual behaviour, pinned: the engine builds every request the same way, so
    // the badge correction (no title, no body) says `mutable_content: true` too,
    // even though the extension will find nothing to enrich in it.
    for caps in with_both_withdraw_settings(true) {
        assert_mutable_content(
            &posts_for_a_badge_only_push(caps).await,
            true,
            &format!("{caps:?}, a badge-only push"),
        );
    }
}

#[tokio::test]
async fn a_device_without_the_extension_gets_mutable_content_false_on_every_push_whatever_nse_withdraw_says(
) {
    for caps in with_both_withdraw_settings(false) {
        for (what, posts) in pushes_of_every_kind(caps).await {
            assert_mutable_content(&posts, false, &format!("{caps:?}, {what}"));
        }
    }
}

#[tokio::test]
async fn a_device_that_registered_before_the_flag_existed_gets_mutable_content_false() {
    // `capabilities` absent (an older build): every flag is false.
    let mut rig = Rig::new().await;
    let t0 = base();
    let msg: ClientMsg = serde_json::from_str(&format!(
        r#"{{"type":"register_push","apns_token":"{}","environment":"sandbox","tz":"UTC"}}"#,
        token_a()
    ))
    .unwrap();
    assert_eq!(
        rig.verb(&msg, PeerTrust::Paired, Some("dev-1")).0,
        Dispatched::Handled
    );
    rig.start(&["kobe"], t0).await;
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("aaaa0001", t0)]), t0);
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;
    assert_mutable_content(&rig.posts().await, false, "no capabilities sent");
}

#[tokio::test]
async fn re_registering_with_different_capabilities_changes_the_flag_on_later_pushes_and_the_same_ones_change_nothing(
) {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register_with("dev-1", &token_a(), "UTC", capabilities(true, false));
    rig.start(&["kobe"], t0).await;

    // The first alert, with the extension on.
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("aaaa0001", t0)]), t0);
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;
    assert_eq!(rig.posts().await.len(), 1);

    // The same registration again is idempotent: no push of its own, same flag.
    rig.register_with("dev-1", &token_a(), "UTC", capabilities(true, false));
    let t1 = t0 + secs(130);
    rig.engine.ingest(
        jobs_frame(
            Some("kobe"),
            vec![awaiting("aaaa0001", t0), awaiting("aaaa0002", t1)],
        ),
        t1,
    );
    rig.engine.step_at(t1).await;
    rig.engine.step_at(t1 + secs(120)).await;
    assert_eq!(rig.posts().await.len(), 2, "one alert per item, no repeats");

    // The phone's build lost the extension (or was reinstalled without it).
    rig.register_with("dev-1", &token_a(), "UTC", capabilities(false, false));
    let t2 = t1 + secs(130);
    rig.engine.ingest(
        jobs_frame(
            Some("kobe"),
            vec![
                awaiting("aaaa0001", t0),
                awaiting("aaaa0002", t1),
                awaiting("aaaa0003", t2),
            ],
        ),
        t2,
    );
    rig.engine.step_at(t2).await;
    rig.engine.step_at(t2 + secs(120)).await;
    assert_eq!(rig.posts().await.len(), 3);

    // And it came back.
    rig.register_with("dev-1", &token_a(), "UTC", capabilities(true, true));
    let t3 = t2 + secs(130);
    rig.engine.ingest(
        jobs_frame(
            Some("kobe"),
            vec![
                awaiting("aaaa0001", t0),
                awaiting("aaaa0002", t1),
                awaiting("aaaa0003", t2),
                awaiting("aaaa0004", t3),
            ],
        ),
        t3,
    );
    rig.engine.step_at(t3).await;
    rig.engine.step_at(t3 + secs(120)).await;

    let posts = rig.posts().await;
    assert_eq!(posts.len(), 4, "{posts:#?}");
    let flags: Vec<&Value> = posts.iter().map(|p| &p["mutable_content"]).collect();
    assert_eq!(
        flags,
        vec![&json!(true), &json!(true), &json!(false), &json!(true)],
        "each push follows the registration in force when it was sent: {posts:#?}"
    );
}

#[tokio::test]
async fn each_device_gets_the_flag_it_registered_with() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register_with("dev-1", &token_a(), "UTC", capabilities(true, false));
    rig.register_with("dev-2", &token_b(), "UTC", capabilities(false, false));
    rig.start(&["kobe"], t0).await;
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("aaaa0001", t0)]), t0);
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;

    let with = rig.posts_to(&token_a()).await;
    let without = rig.posts_to(&token_b()).await;
    assert_eq!((with.len(), without.len()), (1, 1));
    assert_mutable_content(&with, true, "the device with the extension");
    assert_mutable_content(&without, false, "the device without it");
}

// ── the same engine over the real sender, against the loopback fake Apple ────
//
// What reaches Apple: path, headers and body, with the JWT's signature checked.
// (The vocabulary of `RelayRequest` is asserted above; this is its wire form.)

fn devices_on_disk(rig: &Rig) -> nostromo::push::devices::DeviceStore {
    nostromo::push::devices::DeviceStore::load(rig.state_dir().join("devices.json"))
}

#[tokio::test]
async fn a_mother_job_reaches_apple_with_the_headers_and_body_the_relay_used_to_build() {
    let mut rig = Rig::on_fake_apns().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("3f9a1c2e", t0)]), t0);
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;

    let seen = rig.fake().sandbox.requests();
    assert_eq!(seen.len(), 1, "{seen:#?}");
    assert_eq!(rig.fake().production.request_count(), 0);
    let r = &seen[0];
    assert_eq!(r.method, "POST");
    assert_eq!(r.path, format!("/3/device/{}", token_a()));
    assert!(r.jwt_signature_ok, "signed with the key");
    assert_eq!(r.header("apns-topic"), fake_apns::TOPIC);
    assert_eq!(r.header("apns-push-type"), "alert");
    assert_eq!(r.header("apns-priority"), "10");
    assert_eq!(
        r.header("apns-expiration"),
        (t0 + secs(120) + Duration::hours(4))
            .timestamp()
            .to_string()
    );
    let item = r.header("apns-collapse-id").to_string();
    assert!(is_hex(&item, 16), "an opaque random item ref: {item}");
    let aps = &r.body["aps"];
    assert_eq!(aps["alert"]["title"], "Mother · kobe");
    assert_eq!(aps["alert"]["body"], "Job 3f9a1c2e asked a question");
    assert_eq!(aps["thread-id"], "kobe");
    assert_eq!(aps["category"], "nostromo.mother");
    assert_eq!(aps["interruption-level"], "active");
    assert_eq!(aps["sound"], "default");
    assert_eq!(aps["badge"], 1);
    assert!(aps.get("mutable-content").is_none());
    assert_eq!(r.body["item"], item.as_str());
    assert_eq!(r.body["kind"], "mother");
    assert_eq!(r.body["host"], "kobe");
    assert_eq!(r.body["ref"], "Job 3f9a1c2e");
    assert_eq!(keys(&r.body), set(&["aps", "item", "kind", "host", "ref"]));
    assert_eq!(
        devices_on_disk(&rig).get("dev-1").unwrap().last_result,
        Some(PushResultClass::Delivered)
    );
}

#[tokio::test]
async fn a_decision_reaches_apple_time_sensitive_and_expiring_at_its_deadline() {
    let mut rig = Rig::on_fake_apns().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    let deadline = t0 + secs(300);
    rig.engine.ingest(
        decision_frame(
            Some("kobe"),
            "req-1",
            Some(deadline),
            Some(AgentClass::Claudia),
            Some(Presence::Active),
        ),
        t0,
    );
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(30)).await;
    let seen = rig.fake().sandbox.requests();
    assert_eq!(seen.len(), 1);
    let r = &seen[0];
    assert_eq!(
        r.header("apns-expiration"),
        deadline.timestamp().to_string()
    );
    assert_eq!(r.body["aps"]["interruption-level"], "time-sensitive");
    assert_eq!(r.body["aps"]["alert"]["title"], "Decision · kobe");
    assert_eq!(r.body["kind"], "decision");
    assert!(r.body.get("ref").is_none(), "a decision has no reference");
}

#[tokio::test]
async fn a_replacement_uses_the_same_collapse_id_and_a_badge_only_push_is_priority_5() {
    let mut rig = Rig::on_fake_apns().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine
        .ingest(jobs_frame(Some("kobe"), vec![awaiting("3f9a1c2e", t0)]), t0);
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;
    rig.engine.ingest(
        jobs_frame(Some("kobe"), vec![running("3f9a1c2e")]),
        t0 + secs(150),
    );
    rig.engine.step_at(t0 + secs(150)).await;
    let seen = rig.fake().sandbox.requests();
    assert_eq!(seen.len(), 2, "{seen:#?}");
    assert_eq!(
        seen[1].header("apns-collapse-id"),
        seen[0].header("apns-collapse-id"),
        "replaces in place"
    );
    assert_eq!(seen[1].body["aps"]["interruption-level"], "passive");
    assert!(seen[1].body["aps"].get("sound").is_none(), "no sound");
    assert_eq!(seen[1].body["resolved"], true);
    assert_eq!(seen[1].header("apns-priority"), "10");

    // An item that never had a notification leaves as a badge-only push.
    let mut quiet = Rig::on_fake_apns().await;
    quiet.register("dev-1", &token_a());
    quiet.engine.ingest(
        jobs_frame(Some("kobe"), vec![awaiting("3f9a1c2e", t0 - secs(3600))]),
        t0,
    );
    quiet.engine.step_at(t0).await;
    quiet
        .engine
        .ingest(jobs_frame(Some("kobe"), vec![]), t0 + secs(4000));
    quiet.engine.step_at(t0 + secs(4000)).await;
    let seen = quiet.fake().sandbox.requests();
    assert_eq!(seen.len(), 1, "{seen:#?}");
    assert_eq!(seen[0].header("apns-priority"), "5");
    assert!(seen[0].body["aps"].get("alert").is_none(), "no text");
    assert_eq!(seen[0].body["aps"]["badge"], 0);
}

#[tokio::test]
async fn a_dead_token_is_forgotten_with_its_schedule_and_the_result_is_kept() {
    let mut rig = Rig::on_fake_apns().await;
    rig.fake()
        .sandbox
        .script(vec![fake_apns::refuse(410, "Unregistered")]);
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine.ingest(
        jobs_frame(
            Some("kobe"),
            vec![
                awaiting("aaaa0001", t0),
                awaiting("aaaa0002", t0 + secs(300)),
            ],
        ),
        t0,
    );
    for t in [0, 120, 300, 420, 600] {
        rig.engine.step_at(t0 + secs(t)).await;
    }
    assert_eq!(
        rig.fake().sandbox.request_count(),
        1,
        "nothing more goes to a dead token"
    );
    let device = devices_on_disk(&rig).get("dev-1").cloned().unwrap();
    assert_eq!(device.apns_token, "", "the token is forgotten");
    assert_eq!(device.last_result, Some(PushResultClass::DeadToken));
    assert_eq!(
        rig.sent_log("dev-1")[0].outcome,
        PushOutcome::RejectedByApple
    );
}

#[tokio::test]
async fn the_environment_a_probe_proved_is_saved_and_used_from_then_on() {
    let mut rig = Rig::on_fake_apns().await;
    // The phone said sandbox; Apple says that token is not a sandbox one.
    rig.fake()
        .sandbox
        .script(vec![fake_apns::refuse(400, "BadDeviceToken")]);
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine.ingest(
        jobs_frame(
            Some("kobe"),
            vec![
                awaiting("aaaa0001", t0),
                awaiting("aaaa0002", t0 + secs(300)),
            ],
        ),
        t0,
    );
    rig.engine.step_at(t0).await;
    rig.engine.step_at(t0 + secs(120)).await;
    assert_eq!(rig.fake().sandbox.request_count(), 1);
    assert_eq!(rig.fake().production.request_count(), 1, "one probe");
    let device = devices_on_disk(&rig).get("dev-1").cloned().unwrap();
    assert_eq!(device.environment, PushEnvironment::Sandbox, "as reported");
    assert_eq!(device.env_confirmed, Some(PushEnvironment::Production));
    assert_eq!(device.last_result, Some(PushResultClass::Delivered));
    assert_eq!(device.apns_token, token_a(), "the token is not dead");

    rig.engine.step_at(t0 + secs(300)).await;
    rig.engine.step_at(t0 + secs(420)).await;
    assert_eq!(rig.fake().sandbox.request_count(), 1, "no second probe");
    assert_eq!(rig.fake().production.request_count(), 2);
}

#[tokio::test]
async fn refused_credentials_and_a_cooldown_log_relay_unreachable_with_no_request() {
    for (answer, class) in [
        (
            fake_apns::refuse(403, "InvalidProviderToken"),
            PushResultClass::CredentialsRefused,
        ),
        (
            fake_apns::Answer::Status(503, None),
            PushResultClass::Unreachable,
        ),
    ] {
        let mut rig = Rig::on_fake_apns().await;
        rig.fake().sandbox.script(vec![answer]);
        let t0 = base();
        rig.register("dev-1", &token_a());
        rig.start(&["kobe"], t0).await;
        rig.engine.ingest(
            jobs_frame(
                Some("kobe"),
                vec![
                    awaiting("aaaa0001", t0),
                    awaiting("aaaa0002", t0 + secs(300)),
                ],
            ),
            t0,
        );
        rig.engine.step_at(t0).await;
        rig.engine.step_at(t0 + secs(120)).await;
        assert_eq!(rig.fake().sandbox.request_count(), 1, "{class:?}");
        assert_eq!(
            devices_on_disk(&rig).get("dev-1").unwrap().last_result,
            Some(class)
        );

        // The next job inside the pause: the clock has not moved.
        rig.engine.step_at(t0 + secs(300)).await;
        rig.engine.step_at(t0 + secs(420)).await;
        assert_eq!(
            rig.fake().sandbox.request_count(),
            1,
            "{class:?}: no request while paused"
        );
        let log = rig.sent_log("dev-1");
        assert_eq!(log.len(), 2, "{class:?}: {log:?}");
        assert!(
            log.iter()
                .all(|e| e.outcome == PushOutcome::RelayUnreachable),
            "{class:?}: {log:?}"
        );
        let last = devices_on_disk(&rig).get("dev-1").unwrap().last_result;
        assert_eq!(
            last,
            Some(if class == PushResultClass::CredentialsRefused {
                PushResultClass::CredentialsRefused
            } else {
                PushResultClass::CoolingDown
            })
        );
    }
}

// ── P1: the primary's own decisions, endings, and withdrawal at once ─────────

fn waiting_now(rig: &Rig, device: &str, now: DateTime<Utc>) -> (Vec<PushWaitingItem>, u32) {
    match rig.engine.waiting_at(device, now) {
        ServerMsg::PushWaiting { items, badge } => (items, badge),
        other => panic!("expected PushWaiting, got {other:?}"),
    }
}

#[tokio::test]
async fn a_decision_on_the_primary_itself_is_listed_and_counted_like_a_satellites() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine.ingest(
        decision_frame(None, "req-own", None, Some(AgentClass::Fred), None),
        t0 + secs(1),
    );
    rig.engine.ingest(
        decision_frame(Some("kobe"), "req-sat", None, Some(AgentClass::Perri), None),
        t0 + secs(1),
    );

    let (items, badge) = waiting_now(&rig, "dev-1", t0 + secs(2));
    assert_eq!((items.len(), badge), (2, 2), "{items:?}");
    let own = items
        .iter()
        .find(|i| i.request_id.as_deref() == Some("req-own"))
        .expect("the primary's own decision is listed");
    assert_eq!(own.kind, PushKind::Decision);
    assert_eq!(own.host, "tokyo", "labelled with the primary's own name");
    assert_eq!(own.agent_class, Some(AgentClass::Fred));
    assert!(items
        .iter()
        .any(|i| i.request_id.as_deref() == Some("req-sat") && i.host == "kobe"));
}

#[tokio::test]
async fn an_ending_is_told_for_ten_minutes_and_then_the_item_is_plain_stale() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    rig.engine.ingest(
        decision_frame(Some("kobe"), "req-1", None, Some(AgentClass::Claudia), None),
        t0 + secs(1),
    );
    let (items, _) = waiting_now(&rig, "dev-1", t0 + secs(2));
    let item_ref = items[0].item_ref.clone();

    let ended_at = t0 + secs(60);
    rig.engine
        .ingest(resolved_frame(Some("kobe"), "req-1"), ended_at);

    let detail = |now: DateTime<Utc>| -> Value {
        serde_json::to_value(rig.engine.detail_at("dev-1", &item_ref, now)).unwrap()
    };
    for (label, now) in [
        ("at once", ended_at),
        ("after nine minutes", ended_at + secs(9 * 60 + 59)),
    ] {
        let v = detail(now);
        assert_eq!(v["waiting"], false, "{label}: {v}");
        assert_eq!(v["ended"]["how"], "answered", "{label}: {v}");
        assert_eq!(v["ended"]["by_host"], "kobe", "{label}: {v}");
    }
    for (label, now) in [
        ("after ten minutes", ended_at + secs(10 * 60 + 1)),
        ("after an hour", ended_at + secs(3600)),
    ] {
        let v = detail(now);
        assert_eq!(v["waiting"], false, "{label}: {v}");
        assert!(v.get("ended").is_none(), "{label}: plain stale: {v}");
        assert!(
            v.get("host").is_none() && v.get("request_id").is_none(),
            "{label}: {v}"
        );
    }
}

#[tokio::test]
async fn a_resolved_decision_is_withdrawn_at_once_for_a_device_told_of_it_and_only_the_badge_is_corrected_for_one_never_told(
) {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&["kobe"], t0).await;
    // The Mac is away, so the decision is posted at once: dev-1 is told.
    rig.engine.ingest(
        decision_frame(
            Some("kobe"),
            "req-1",
            None,
            Some(AgentClass::Claudia),
            Some(Presence::Away),
        ),
        t0,
    );
    rig.engine.step_at(t0).await;
    assert_eq!(rig.posts_to(&token_a()).await.len(), 1, "dev-1 was told");

    // dev-2 pairs while it waits: it counts the decision but is never sent it.
    rig.register("dev-2", &token_b());
    rig.engine.step_at(t0 + secs(5)).await;
    assert!(rig.posts_to(&token_b()).await.is_empty());
    assert_eq!(rig.waiting("dev-2").1, 1);

    // A device answers; in the very step the resolution arrives, both are corrected.
    let mut resolved = resolved_frame(Some("kobe"), "req-1");
    if let ServerMsg::DecisionResolved { by_device, .. } = &mut resolved {
        *by_device = Some("Ada's iPad".into());
    }
    rig.engine.ingest(resolved, t0 + secs(20));
    rig.engine.step_at(t0 + secs(20)).await;

    let told = rig.posts_to(&token_a()).await;
    assert_eq!(told.len(), 2, "{told:#?}");
    let (alert, replacement) = (&told[0], &told[1]);
    assert_eq!(
        replacement["collapse_id"], alert["collapse_id"],
        "replaced in place"
    );
    assert_eq!(replacement["interruption_level"], "passive");
    assert_eq!(replacement["title"], "Decision · kobe");
    assert_eq!(replacement["body"], "Claudia no longer needs you");
    assert_eq!(replacement["badge"], 0);
    assert_eq!(replacement["data"]["resolved"], true);

    let never = rig.posts_to(&token_b()).await;
    assert_eq!(never.len(), 1, "{never:#?}");
    assert!(
        never[0].get("title").is_none() && never[0].get("body").is_none(),
        "a badge-only correction says nothing: {}",
        never[0]
    );
    assert_eq!(never[0]["badge"], 0);
    assert_eq!(never[0]["data"]["resolved"], true);

    // Who answered is never part of what Apple is handed.
    for p in told.iter().chain(never.iter()) {
        assert!(!p.to_string().contains("Ada's iPad"), "{p}");
    }
}

#[tokio::test]
async fn a_decision_resolved_in_the_same_step_it_started_is_withdrawn_without_waiting_for_a_later_one(
) {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&[], t0).await;
    rig.engine.ingest(
        decision_frame(
            None,
            "req-1",
            None,
            Some(AgentClass::Fred),
            Some(Presence::Away),
        ),
        t0,
    );
    rig.engine.step_at(t0).await;
    assert_eq!(rig.posts().await.len(), 1);

    rig.engine
        .ingest(resolved_frame(None, "req-1"), t0 + secs(1));
    rig.engine.step_at(t0 + secs(1)).await;
    let posts = rig.posts().await;
    assert_eq!(
        posts.len(),
        2,
        "withdrawn in the step that saw the resolution: {posts:#?}"
    );
    assert_eq!(posts[1]["collapse_id"], posts[0]["collapse_id"]);
    assert_eq!(posts[1]["body"], "Fred no longer needs you");
    assert_eq!(posts[1]["badge"], 0);
}

// ── a row moving between groups is not news ──────────────────────────────────

/// A frame whose queue is split into the rows that need the operator and the
/// hidden ones, as the curated queue publishes it.
fn grouped_frame(visible: Vec<PrQueueItem>, hidden: Vec<PrQueueItem>) -> ServerMsg {
    frame_of(
        &nostromo::data::perri_queue::PrQueueSnapshot {
            generated_at: Some(base()),
            items: visible,
            stale: false,
            error: None,
            review_rules: Default::default(),
            hidden,
            curation: None,
            unlisted: vec![],
        },
        None,
    )
}

#[tokio::test]
async fn moving_a_review_between_needs_you_and_awaiting_author_pushes_nothing_and_withdraws_nothing(
) {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&[], t0).await;

    let w1 = requested(4821);
    let other = requested(4822);
    rig.engine.ingest(
        grouped_frame(vec![w1.clone(), other.clone()], vec![]),
        t0 + secs(1),
    );
    // W1 goes to awaiting author, then comes back.
    rig.engine.ingest(
        grouped_frame(vec![other.clone()], vec![w1.clone()]),
        t0 + secs(60),
    );
    rig.engine.ingest(
        grouped_frame(vec![w1.clone(), other.clone()], vec![]),
        t0 + secs(120),
    );
    for t in [1, 60, 120, 125, 600, 3600] {
        rig.engine.step_at(t0 + secs(t)).await;
    }

    assert!(
        rig.posts().await.is_empty(),
        "no push for a row that only changed group: {:#?}",
        rig.posts().await
    );
    let (items, badge) = rig.waiting("dev-1");
    assert_eq!((items.len(), badge), (2, 2), "and nothing was withdrawn");

    // While hidden it is still the same item: counted, not withdrawn.
    rig.engine
        .ingest(grouped_frame(vec![other], vec![w1]), t0 + secs(3700));
    let (items, badge) = rig.waiting("dev-1");
    assert_eq!((items.len(), badge), (2, 2));
}

#[tokio::test]
async fn moving_a_review_between_needs_you_and_approved_replies_pushes_nothing_and_withdraws_nothing(
) {
    use nostromo::data::perri_curation::{QueueGroup, QueueReason};
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.start(&[], t0).await;

    let w1 = requested(4821);
    let replied = PrQueueItem {
        group: Some(QueueGroup::ApprovedReplies),
        reason: Some(QueueReason::AuthorReplied),
        ..w1.clone()
    };
    let other = requested(4822);
    rig.engine.ingest(
        grouped_frame(vec![w1.clone(), other.clone()], vec![]),
        t0 + secs(1),
    );
    rig.engine.ingest(
        grouped_frame(vec![other.clone()], vec![replied.clone()]),
        t0 + secs(60),
    );
    rig.engine.ingest(
        grouped_frame(vec![w1.clone(), other.clone()], vec![]),
        t0 + secs(120),
    );
    for t in [1, 60, 120, 125, 600, 3600] {
        rig.engine.step_at(t0 + secs(t)).await;
    }
    assert!(
        rig.posts().await.is_empty(),
        "no push for a row that only changed group: {:#?}",
        rig.posts().await
    );
    let (items, badge) = rig.waiting("dev-1");
    assert_eq!((items.len(), badge), (2, 2), "and nothing was withdrawn");

    // While in approved replies it is still the same item: counted, not withdrawn.
    rig.engine
        .ingest(grouped_frame(vec![other], vec![replied]), t0 + secs(3700));
    let (items, badge) = rig.waiting("dev-1");
    assert_eq!((items.len(), badge), (2, 2));
}

// ── whether the review queues behind a spoken count are current ──────────────

/// A queue that was fetched once and whose latest fetch failed, as the daemon's
/// builder frames it.
fn stale_frame(host: Option<&str>, items: Vec<PrQueueItem>) -> ServerMsg {
    let snapshot = nostromo::data::perri_queue::PrQueueSnapshot {
        generated_at: Some(base()),
        items,
        stale: true,
        error: Some("GitHub search failed: timed out".into()),
        review_rules: Default::default(),
        hidden: vec![],
        curation: None,
        unlisted: vec![],
    };
    frame_of(&snapshot, host)
}

fn reviews_current(rig: &Rig, at: DateTime<Utc>) -> bool {
    rig.engine.voice_waiting("dev-1", at).reviews_current
}

#[tokio::test]
async fn reviews_are_current_only_once_a_queue_has_been_fetched() {
    let rig = Rig::new().await;
    let t0 = base();
    assert!(!reviews_current(&rig, t0), "a fresh engine");
    rig.engine.ingest(unfetched_frame(None), t0);
    assert!(!reviews_current(&rig, t0), "nothing fetched yet");
    rig.engine.ingest(fetched_frame(None, vec![]), t0);
    assert!(reviews_current(&rig, t0), "an empty queue that was fetched");
}

#[tokio::test]
async fn a_failed_or_restarted_fetch_makes_reviews_not_current_until_a_healthy_one() {
    let mut rig = Rig::new().await;
    let t0 = base();
    rig.register("dev-1", &token_a());
    rig.engine
        .ingest(fetched_frame(None, vec![requested(4821)]), t0);
    assert!(reviews_current(&rig, t0), "control");

    for (what, bad) in [
        ("stale", stale_frame(None, vec![requested(4821)])),
        ("restarted", unfetched_frame(None)),
    ] {
        rig.engine.ingest(bad, t0);
        assert!(!reviews_current(&rig, t0), "{what}");
        // The last known review is still listed; only its currency is lost.
        assert_eq!(
            rig.engine.voice_waiting("dev-1", t0).items.len(),
            1,
            "{what}"
        );
        rig.engine
            .ingest(fetched_frame(None, vec![requested(4821)]), t0);
        assert!(reviews_current(&rig, t0), "healthy again after {what}");
    }
}

#[tokio::test]
async fn every_satellite_heard_from_must_have_a_current_queue_until_it_is_forgotten() {
    let rig = Rig::new().await;
    let t0 = base();
    rig.engine.ingest(fetched_frame(None, vec![]), t0);
    rig.engine.ingest(jobs_frame(Some("kobe"), vec![]), t0);
    assert!(!reviews_current(&rig, t0), "kobe's queue was never fetched");
    rig.engine.ingest(fetched_frame(Some("kobe"), vec![]), t0);
    assert!(reviews_current(&rig, t0), "both fetched");
    rig.engine.ingest(stale_frame(Some("kobe"), vec![]), t0);
    assert!(!reviews_current(&rig, t0), "kobe's latest fetch failed");
    // A healthy local frame does not speak for kobe.
    rig.engine.ingest(fetched_frame(None, vec![]), t0);
    assert!(!reviews_current(&rig, t0), "still kobe");

    // Gone and silent for more than ten minutes: it no longer counts.
    rig.engine.ingest(hosts_frame(&[], t0), t0);
    rig.engine.housekeeping(None, t0 + secs(601));
    assert!(reviews_current(&rig, t0 + secs(601)), "kobe was forgotten");
}

#[tokio::test]
async fn a_stale_retained_frame_filled_in_for_an_unheard_host_is_not_current() {
    let rig = Rig::new().await;
    // The reconcile runs on the engine's own (real) start, so real instants.
    let t0 = Utc::now();
    rig.engine.ingest(fetched_frame(None, vec![]), t0);
    let retained: nostromo::push::RetainedSource =
        Arc::new(|| vec![stale_frame(Some("osaka"), vec![])]);
    let later = t0 + secs(31);
    rig.engine.housekeeping(Some(&retained), later);
    assert!(!reviews_current(&rig, later));
}
