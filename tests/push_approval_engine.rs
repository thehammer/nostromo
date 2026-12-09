//! Device approvals slice 2b: the push engine's `Approval` kind, end to end, in process.
//!
//! A real `PushEngine` against a `wiremock` relay, on a fabricated clock, driven the
//! way `tests/push_engine.rs` drives it: `ingest(frame, now)` is what the broadcast
//! channel delivers, `step_at(now)` plans AND sends, a paired phone's verbs go through
//! `dispatch`. Nothing touches AWS, Apple or a real token.
//!
//! What a phone is told about a tool request that waits on a Mac (`docs/device-approvals.md`,
//! "Push", and `.claude/wip/plan-2b.md`):
//!
//! * one item per **session** (host + tag), not per request;
//! * pushed, listed and counted only for a device that registered
//!   `capabilities.approvals`, has the "Approvals" switch on, and which the injected
//!   [`ApprovalEligibility`] says may answer on that host;
//! * due 30 s after the session started waiting; time-sensitive; priority 10; expires 15 min
//!   after it is sent; never coalesced; held by quiet hours; `mutable_content` always false;
//! * nothing for a device attached to that session's chat with cards; a quiet (passive)
//!   re-ask within 120 s of the session's last audible alert; one collapse id per session;
//! * the request itself never appears: text is the closed vocabulary, the tag only reaches
//!   an eligible device's `push_detail`, and no text is ever returned for an approval.
//!
//! Timeline: every host is seeded at `t0()` and the device takes its baseline step then, so
//! the approval frames come `APPROVAL_SEED_WINDOW + 5 s` later (`at(0)`), after the engine
//! has heard from the host for long enough that they are not "already waiting" (D8).
//! `at(n)` is `n` seconds after the approval's first frame.
//!
//! The canary below is assembled at run time so that its literal is not in this file.

#![allow(clippy::too_many_arguments)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};
use nostromo::config::PushConfig;
use nostromo::ipc::peer::PeerTrust;
use nostromo::ipc::protocol::{ClientMsg, ServerMsg};
use nostromo::mother::MotherJob;
use nostromo::push::vocab::{conforms, VocabContext};
use nostromo::push::wire::{
    AgentClass, HostClass, PushCapabilities, PushEnvironment, PushKind, PushOutcome, PushPrefs,
    PushSentEntry, PushWaitingItem, QuietHours,
};
use nostromo::push::{
    ApprovalEligibility, ConfigSource, Dispatched, PushEngine, APPROVAL_SEED_WINDOW,
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::mpsc;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

// ── time ─────────────────────────────────────────────────────────────────────

/// 10:00 UTC today: outside default quiet hours, before 17:30.
fn t0() -> DateTime<Utc> {
    Utc::now()
        .date_naive()
        .and_hms_opt(10, 0, 0)
        .unwrap()
        .and_utc()
}

fn secs(n: i64) -> Duration {
    Duration::seconds(n)
}

/// `n` seconds after the first approval frame (which is long enough after the host was first heard).
fn at(n: i64) -> DateTime<Utc> {
    t0() + APPROVAL_SEED_WINDOW + secs(5) + secs(n)
}

// ── fixtures ─────────────────────────────────────────────────────────────────

const PERSONAL: &str = "sendai";
const WORK: &str = "kobe";

fn token_a() -> String {
    "ab".repeat(32)
}
fn token_b() -> String {
    "cd".repeat(32)
}
fn token_c() -> String {
    "ef".repeat(32)
}

/// A string that must never reach a relay, a log or an ineligible device. Assembled at run time.
fn canary() -> String {
    ["CAN", "ARY"].concat()
}

/// The session tag of the `n`th session: it carries the canary.
fn tag(n: u32) -> String {
    format!("claudia-{}-{n}", canary())
}

fn approvals() -> PushCapabilities {
    PushCapabilities {
        approvals: true,
        ..Default::default()
    }
}

fn ok_response() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"apns_status": 200}))
}

// ── the eligibility the primary would inject, as a test double ───────────────

/// Which `(host, device)` pairs may answer, and which devices are attached with cards.
#[derive(Default)]
struct Eligibility {
    may: Mutex<BTreeSet<(String, String)>>,
    attached: Mutex<BTreeSet<(String, String, String)>>,
    /// `(host, tag)` sessions their host does not publish (kept or marked).
    unshared: Mutex<BTreeSet<(String, String)>>,
    /// Hosts whose uplink is down, or up and not yet settled: as the hub, nothing is
    /// accepted and nothing is published for them.
    away: Mutex<BTreeSet<String>>,
    republishing: Mutex<BTreeSet<String>>,
}

impl Eligibility {
    fn unshare(&self, host: &str, tag: &str) {
        self.unshared
            .lock()
            .unwrap()
            .insert((host.to_string(), tag.to_string()));
    }
    fn reshare(&self, host: &str, tag: &str) {
        self.unshared
            .lock()
            .unwrap()
            .remove(&(host.to_string(), tag.to_string()));
    }
    fn uplink_drops(&self, host: &str) {
        self.away.lock().unwrap().insert(host.to_string());
    }
    fn uplink_settles(&self, host: &str) {
        self.away.lock().unwrap().remove(host);
        self.republishing.lock().unwrap().remove(host);
    }
    /// The uplink is back and its report is in, but its tags are not republished yet.
    fn uplink_republishing(&self, host: &str) {
        self.republishing.lock().unwrap().insert(host.to_string());
    }
    fn allow(&self, host: &str, device: &str) {
        self.may
            .lock()
            .unwrap()
            .insert((host.to_string(), device.to_string()));
    }
    fn revoke(&self, host: &str, device: &str) {
        self.may
            .lock()
            .unwrap()
            .remove(&(host.to_string(), device.to_string()));
    }
    fn attach(&self, device: &str, host: &str, tag: &str) {
        self.attached.lock().unwrap().insert((
            device.to_string(),
            host.to_string(),
            tag.to_string(),
        ));
    }
    fn detach(&self, device: &str, host: &str, tag: &str) {
        self.attached.lock().unwrap().remove(&(
            device.to_string(),
            host.to_string(),
            tag.to_string(),
        ));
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
    fn session_shared(&self, host: &str, tag: &str) -> bool {
        !self.away.lock().unwrap().contains(host)
            && !self.republishing.lock().unwrap().contains(host)
            && !self
                .unshared
                .lock()
                .unwrap()
                .contains(&(host.to_string(), tag.to_string()))
    }
    fn host_settled(&self, host: &str) -> bool {
        !self.away.lock().unwrap().contains(host)
            && !self.republishing.lock().unwrap().contains(host)
    }
    fn attached_with_cards(&self, device_id: &str, host: &str, tag: &str) -> bool {
        self.attached.lock().unwrap().contains(&(
            device_id.to_string(),
            host.to_string(),
            tag.to_string(),
        ))
    }
}

// ── the rig ──────────────────────────────────────────────────────────────────

struct Rig {
    relay: MockServer,
    engine: Arc<PushEngine>,
    elig: Arc<Eligibility>,
    tmp: TempDir,
    tx: mpsc::UnboundedSender<ServerMsg>,
    rx: mpsc::UnboundedReceiver<ServerMsg>,
    tokens: BTreeMap<String, String>,
}

impl Rig {
    /// `sendai` is personal, `kobe` is work; an eligibility double is injected (nobody may answer yet).
    async fn new() -> Self {
        Self::build(true, |_| {}).await
    }

    async fn with_config(edit: impl FnOnce(&mut PushConfig)) -> Self {
        Self::build(true, edit).await
    }

    /// The engine as built before anyone injects an eligibility.
    async fn without_eligibility() -> Self {
        Self::build(false, |_| {}).await
    }

    async fn build(inject: bool, edit: impl FnOnce(&mut PushConfig)) -> Self {
        let relay = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/push"))
            .respond_with(ok_response())
            .mount(&relay)
            .await;
        let tmp = TempDir::new().unwrap();
        let token = tmp.path().join("relay-token");
        std::fs::write(&token, "fake-relay-token\n").unwrap();
        let mut cfg = PushConfig {
            relay_url: Some(relay.uri()),
            relay_token_path: Some(token),
            state_dir: Some(tmp.path().join("push")),
            ..Default::default()
        };
        cfg.hosts.insert(PERSONAL.to_string(), HostClass::Personal);
        cfg.hosts.insert(WORK.to_string(), HostClass::Work);
        edit(&mut cfg);
        let cfg = Arc::new(Mutex::new(cfg));
        let source: ConfigSource = Arc::new(move || cfg.lock().unwrap().clone());
        let engine = PushEngine::new(source, "tokyo".into(), None).expect("an engine");
        let elig = Arc::new(Eligibility::default());
        if inject {
            engine.set_approval_eligibility(Arc::clone(&elig) as Arc<dyn ApprovalEligibility>);
        }
        let (tx, rx) = mpsc::unbounded_channel();
        Rig {
            relay,
            engine,
            elig,
            tmp,
            tx,
            rx,
            tokens: BTreeMap::new(),
        }
    }

    // ── a phone's verbs ──────────────────────────────────────────────────────

    fn paired(&mut self, device: &str, msg: &ClientMsg) -> Vec<ServerMsg> {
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

    /// Register a phone and (optionally) let it answer for `host`.
    fn device(&mut self, device: &str, token: &str, caps: PushCapabilities) {
        self.tokens.insert(device.to_string(), token.to_string());
        let replies = self.paired(
            device,
            &ClientMsg::RegisterPush {
                apns_token: token.to_string(),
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

    /// A registered phone with the approvals capability that may answer for `PERSONAL`.
    fn eligible_device(&mut self, device: &str, token: &str) {
        self.device(device, token, approvals());
        self.elig.allow(PERSONAL, device);
    }

    fn set_prefs(&mut self, device: &str, prefs: PushPrefs) {
        let replies = self.paired(device, &ClientMsg::SetPushPrefs { prefs });
        assert!(matches!(replies.last(), Some(ServerMsg::PushStatus(_))));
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

    /// The approvals a device is told are waiting.
    fn approvals_waiting(&mut self, device: &str) -> Vec<PushWaitingItem> {
        self.waiting(device)
            .0
            .into_iter()
            .filter(|i| i.kind == PushKind::Approval)
            .collect()
    }

    fn detail(&mut self, device: &str, item_ref: &str) -> Detail {
        let replies = self.paired(
            device,
            &ClientMsg::PushDetail {
                item_ref: item_ref.to_string(),
            },
        );
        assert_eq!(replies.len(), 1, "{replies:?}");
        let json = serde_json::to_value(&replies[0]).unwrap();
        match replies.into_iter().next().unwrap() {
            ServerMsg::PushDetail {
                item_ref,
                waiting,
                text,
                host,
                tag,
            } => Detail {
                item_ref,
                waiting,
                text,
                host,
                tag,
                json,
            },
            other => panic!("expected PushDetail, got {other:?}"),
        }
    }

    // ── what reached the relay ───────────────────────────────────────────────

    async fn posts(&self) -> Vec<Value> {
        self.relay
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .map(|r| serde_json::from_slice(&r.body).expect("a JSON body"))
            .collect()
    }

    async fn posts_to(&self, token: &str) -> Vec<Value> {
        self.posts()
            .await
            .into_iter()
            .filter(|p| p["apns_token"] == token)
            .collect()
    }

    // ── time and sources ─────────────────────────────────────────────────────

    /// Seed both hosts with empty snapshots at `t0()` and take every registered device's baseline step.
    async fn begin(&mut self) {
        for host in [PERSONAL, WORK] {
            self.engine.ingest(jobs_frame(host, vec![]), t0());
            self.engine.ingest(queue_frame(host), t0());
        }
        self.engine.step_at(t0()).await;
    }

    async fn step(&self, now: DateTime<Utc>) {
        self.engine.step_at(now).await;
    }

    /// Ingest `frame` at `now` and step at `now`, as the engine's loop does.
    async fn feed(&self, frame: ServerMsg, now: DateTime<Utc>) {
        self.engine.ingest(frame, now);
        self.engine.step_at(now).await;
    }

    /// The session `tag` on `PERSONAL` holds `count` requests a device may answer.
    async fn ask(&self, tag: &str, count: u32, now: DateTime<Utc>) {
        self.feed(approval_frame(PERSONAL, tag, count), now).await;
    }

    /// The session is answered (nothing is held any more).
    async fn answer(&self, tag: &str, now: DateTime<Utc>) {
        self.feed(answered_frame(PERSONAL, tag), now).await;
    }

    /// The state directory's files, as text.
    fn state_files(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        if let Ok(dir) = std::fs::read_dir(self.tmp.path().join("push")) {
            for entry in dir.flatten() {
                if let Ok(text) = std::fs::read_to_string(entry.path()) {
                    out.push((entry.file_name().to_string_lossy().to_string(), text));
                }
            }
        }
        out
    }
}

struct Detail {
    item_ref: String,
    waiting: bool,
    text: Option<String>,
    host: Option<String>,
    tag: Option<String>,
    json: Value,
}

// ── frames ───────────────────────────────────────────────────────────────────

fn job_json(suffix: &str, paused_at: DateTime<Utc>) -> MotherJob {
    serde_json::from_value(json!({
        "id": format!("20261126T100000Z-{suffix}"),
        "state": "awaiting",
        "paused_reason": "user",
        "paused_at": paused_at.to_rfc3339(),
    }))
    .unwrap()
}

fn jobs_frame(host: &str, jobs: Vec<MotherJob>) -> ServerMsg {
    ServerMsg::MotherJobs {
        jobs,
        host: Some(host.to_string()),
    }
}

fn queue_frame(host: &str) -> ServerMsg {
    ServerMsg::PerriState {
        tag: "f-00000000".into(),
        queue: vec![],
        current: None,
        jira_site: None,
        host: Some(host.to_string()),
        queue_unfetched: false,
    }
}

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

/// An `approval_pending` as the primary's engine sees it from a personal satellite whose
/// focus-level gate is open: Claudia asked, no repository.
fn approval_frame(host: &str, tag: &str, count: u32) -> ServerMsg {
    stamped_frame(
        Some(host),
        tag,
        count,
        true,
        Some(AgentClass::Claudia),
        None,
    )
}

fn stamped_frame(
    host: Option<&str>,
    tag: &str,
    count: u32,
    may_answer: bool,
    agent: Option<AgentClass>,
    repo: Option<(&str, &str)>,
) -> ServerMsg {
    ServerMsg::ApprovalPending {
        tag: tag.to_string(),
        count,
        host: host.map(str::to_string),
        devices_may_answer: may_answer,
        agent_class: agent,
        repo: repo.map(|(r, _)| r.to_string()),
        repo_owner: repo.map(|(_, o)| o.to_string()),
    }
}

/// Nothing is held for the session any more: what the broker sends when the last request is answered.
fn answered_frame(host: &str, tag: &str) -> ServerMsg {
    stamped_frame(Some(host), tag, 0, false, None, None)
}

// ── assertions on what the relay saw ─────────────────────────────────────────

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

fn data_kind(p: &Value) -> &str {
    p["data"]["kind"].as_str().unwrap()
}

fn has_text(p: &Value) -> bool {
    p.get("title").is_some()
}

fn title(p: &Value) -> &str {
    p["title"].as_str().unwrap_or("")
}

fn body(p: &Value) -> &str {
    p["body"].as_str().unwrap_or("")
}

fn only_kind(posts: &[Value], kind: &str) -> Vec<Value> {
    posts
        .iter()
        .filter(|p| data_kind(p) == kind)
        .cloned()
        .collect()
}

/// What every push about an approval has in common: an alert push, exactly the relay's
/// fields, `mutable_content` false whatever the phone can do, a `data` of `item`, `kind`,
/// `host` (and `resolved` once it ends) and never a `ref`, and no trace of the session's tag.
fn assert_approval_request(p: &Value) {
    assert_eq!(p["push_type"], "alert", "{p}");
    assert_eq!(data_kind(p), "approval", "{p}");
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
    if has_text(p) {
        allowed.insert("title".into());
        allowed.insert("body".into());
        assert!(p.get("body").is_some(), "title and body come together: {p}");
    }
    assert_eq!(keys(p), allowed, "{p}");
    assert!(is_hex(p["push_id"].as_str().unwrap(), 32), "{p}");
    assert_eq!(
        p["mutable_content"], false,
        "the extension never runs for an approval: {p}"
    );
    let data = keys(&p["data"]);
    assert!(
        data == set(&["item", "kind", "host"])
            || data == set(&["item", "kind", "host", "resolved"]),
        "no ref, no tag, nothing but the routing facts: {p}"
    );
    assert_eq!(p["data"]["item"], p["collapse_id"], "{p}");
    assert!(is_hex(p["collapse_id"].as_str().unwrap(), 16), "{p}");
    assert_eq!(p["data"]["host"], p["thread_id"], "{p}");
    assert!(
        !p.to_string().contains(&canary()),
        "the session's tag reached the relay: {p}"
    );
}

/// An approval's alert: time-sensitive, priority 10, expiring 15 minutes after it was sent.
fn assert_approval_alert(p: &Value, sent: DateTime<Utc>, title_is: &str, body_is: &str) {
    assert_approval_request(p);
    assert_eq!(title(p), title_is, "{p}");
    assert_eq!(body(p), body_is, "{p}");
    assert_eq!(p["interruption_level"], "time-sensitive", "{p}");
    assert_eq!(p["priority"], 10, "{p}");
    assert_eq!(
        p["expiration_unix"],
        (sent + secs(900)).timestamp(),
        "expires 15 minutes after it was sent: {p}"
    );
    assert!(p["data"].get("resolved").is_none(), "{p}");
}

/// The passive replacement of a delivered approval notification.
fn assert_approval_withdrawal(p: &Value, collapse_id: &str, title_is: &str, body_is: &str) {
    assert_approval_request(p);
    assert_eq!(title(p), title_is, "{p}");
    assert_eq!(body(p), body_is, "{p}");
    assert_eq!(p["interruption_level"], "passive", "{p}");
    assert_eq!(p["collapse_id"], collapse_id, "replaced in place: {p}");
    assert_eq!(p["data"]["resolved"], true, "{p}");
}

/// A push that only corrects the badge: no title, no body.
fn assert_badge_only(p: &Value, badge: u32) {
    assert_approval_request(p);
    assert!(!has_text(p), "badge-only carries no text: {p}");
    assert_eq!(p["badge"], badge, "{p}");
    assert_eq!(p["data"]["resolved"], true, "{p}");
}

// ═════════════════════════════════════════════════════════════════════════════
// Timing: the 30 s grace, the alert, its withdrawal
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_request_answered_at_the_mac_within_30_seconds_never_buzzes_the_phone() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;

    rig.ask(&tag(1), 1, at(0)).await;
    rig.step(at(15)).await;
    rig.step(at(28)).await;
    assert!(rig.posts().await.is_empty(), "nothing inside the grace");

    // Answered at the Mac at 29 s.
    rig.answer(&tag(1), at(29)).await;
    for t in [30, 31, 60, 600] {
        rig.step(at(t)).await;
    }
    assert!(
        rig.posts().await.is_empty(),
        "never sent: {:?}",
        rig.posts().await
    );
    let log = rig.sent_log("dev-1");
    assert_eq!(log.len(), 1, "{log:#?}");
    assert_eq!(log[0].outcome, PushOutcome::SkippedResolvedInGrace);
    assert_eq!(log[0].kind, "approval");
    assert_eq!(log[0].host, PERSONAL);
    assert_eq!(rig.waiting("dev-1").1, 0, "and it no longer counts");
}

#[tokio::test]
async fn a_request_still_held_at_31_seconds_is_one_time_sensitive_alert_then_a_passive_replacement()
{
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;

    rig.ask(&tag(1), 1, at(0)).await;
    rig.step(at(29)).await;
    assert!(rig.posts().await.is_empty(), "never before 30 s");
    rig.step(at(31)).await;

    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1, "exactly one alert: {posts:#?}");
    let alert = &posts[0];
    assert_approval_alert(
        alert,
        at(31),
        "Approval · sendai",
        "Claudia is waiting for your approval",
    );
    assert_eq!(alert["thread_id"], PERSONAL);
    assert_eq!(alert["badge"], 1);
    assert_eq!(alert["apns_token"], token_a());
    assert_eq!(alert["data"]["host"], PERSONAL);
    let collapse = alert["collapse_id"].as_str().unwrap().to_string();

    // One notification per session over its life: no reminders.
    for t in [32, 120, 600] {
        rig.step(at(t)).await;
    }
    assert_eq!(rig.posts().await.len(), 1);

    // The Mac's answer: the notification is replaced in place, silently, with a corrected badge.
    rig.answer(&tag(1), at(700)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 2, "{posts:#?}");
    assert_approval_withdrawal(
        &posts[1],
        &collapse,
        "Approval · sendai",
        "Claudia no longer needs you",
    );
    assert_eq!(posts[1]["badge"], 0);

    let log = rig.sent_log("dev-1");
    assert_eq!(
        log.iter().map(|e| e.outcome).collect::<Vec<_>>(),
        vec![PushOutcome::DeliveredToApple, PushOutcome::Withdrawn]
    );
    assert!(log
        .iter()
        .all(|e| e.kind == "approval" && e.host == PERSONAL));
    assert_eq!(log[0].body, "Claudia is waiting for your approval");
    assert_eq!(log[1].body, "Claudia no longer needs you");
    // Nothing of the session's tag is kept on disk or in the log the phone reads.
    assert!(!serde_json::to_string(&log).unwrap().contains(&canary()));
    for (name, text) in rig.state_files() {
        assert!(!text.contains(&canary()), "{name} holds the session's tag");
    }
}

#[tokio::test]
async fn the_approval_grace_is_configurable_and_defaults_to_thirty_seconds() {
    let mut rig = Rig::with_config(|cfg| cfg.approval_grace_secs = Some(5)).await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;
    rig.ask(&tag(1), 1, at(0)).await;
    rig.step(at(4)).await;
    assert!(rig.posts().await.is_empty());
    rig.step(at(5)).await;
    assert_eq!(rig.posts().await.len(), 1, "alerted at the configured 5 s");

    // The default is exactly 30 s: at 30 it is due, at 29 it is not.
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;
    rig.ask(&tag(1), 1, at(0)).await;
    rig.step(at(29)).await;
    assert!(rig.posts().await.is_empty());
    rig.step(at(30)).await;
    assert_eq!(rig.posts().await.len(), 1);
}

#[tokio::test]
async fn a_session_that_asks_again_inside_its_grace_starts_a_new_grace() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;
    rig.ask(&tag(1), 1, at(0)).await;
    rig.answer(&tag(1), at(10)).await;
    rig.ask(&tag(1), 1, at(20)).await;
    rig.step(at(31)).await;
    assert!(
        rig.posts().await.is_empty(),
        "the first ask is over; the second has waited 11 s"
    );
    rig.step(at(50)).await;
    assert_eq!(rig.posts().await.len(), 1, "30 s after the second ask");
}

#[tokio::test]
async fn three_requests_held_in_one_session_are_one_alert_that_says_how_many() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;

    rig.ask(&tag(1), 1, at(0)).await;
    let first_ref = rig.approvals_waiting("dev-1")[0].item_ref.clone();
    rig.ask(&tag(1), 2, at(10)).await;
    rig.ask(&tag(1), 3, at(20)).await;
    assert!(rig.posts().await.is_empty());
    assert_eq!(
        rig.approvals_waiting("dev-1").len(),
        1,
        "one item per session, not per request"
    );
    assert_eq!(rig.approvals_waiting("dev-1")[0].item_ref, first_ref);

    // The grace counts from the session's first request, not its latest.
    rig.step(at(30)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1, "{posts:#?}");
    assert_approval_alert(
        &posts[0],
        at(30),
        "Approval · sendai",
        "Claudia is waiting for your approval · 3 requests",
    );
    assert_eq!(posts[0]["collapse_id"], first_ref.as_str());

    // The count is what it was when it was sent: more requests do not buzz again.
    rig.ask(&tag(1), 4, at(60)).await;
    rig.step(at(300)).await;
    assert_eq!(rig.posts().await.len(), 1);
}

#[tokio::test]
async fn two_sessions_are_two_notifications_each_in_its_own_slot() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;
    rig.ask(&tag(1), 1, at(0)).await;
    rig.ask(&tag(2), 1, at(0)).await;
    rig.step(at(31)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 2, "{posts:#?}");
    for p in &posts {
        assert_approval_alert(
            p,
            at(31),
            "Approval · sendai",
            "Claudia is waiting for your approval",
        );
        assert_eq!(p["badge"], 2);
    }
    assert_ne!(posts[0]["collapse_id"], posts[1]["collapse_id"]);
    // Ending one replaces only its own.
    rig.answer(&tag(1), at(60)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 3);
    assert!(
        posts[2]["collapse_id"] == posts[0]["collapse_id"]
            || posts[2]["collapse_id"] == posts[1]["collapse_id"]
    );
    assert_eq!(posts[2]["badge"], 1);
}

// ═════════════════════════════════════════════════════════════════════════════
// Who is told: eligibility, capability, switches, gates
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn only_the_device_the_host_accepts_is_pushed_and_only_it_counts_the_approval() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    // dev-2 registered the capability but does not hold Act / is not accepted by this host.
    rig.device("dev-2", &token_b(), approvals());
    rig.begin().await;

    rig.ask(&tag(1), 1, at(0)).await;
    rig.step(at(31)).await;

    assert_eq!(rig.posts_to(&token_a()).await.len(), 1);
    assert!(
        rig.posts_to(&token_b()).await.is_empty(),
        "the other device is not told: {:#?}",
        rig.posts().await
    );
    let (items, badge) = rig.waiting("dev-1");
    assert_eq!((items.len(), badge), (1, 1));
    assert_eq!(items[0].kind, PushKind::Approval);
    assert_eq!(items[0].host, PERSONAL);
    assert_eq!(items[0].ref_, None, "an approval has no ref");
    let (items, badge) = rig.waiting("dev-2");
    assert!(items.is_empty(), "{items:?}");
    assert_eq!(badge, 0, "and it does not count it");
    assert!(rig.sent_log("dev-2").is_empty());

    // Ending it replaces the notification on the device that has one, and tells the other nothing.
    rig.answer(&tag(1), at(60)).await;
    assert_eq!(rig.posts_to(&token_a()).await.len(), 2);
    assert!(rig.posts_to(&token_b()).await.is_empty());
}

#[tokio::test]
async fn the_eligibility_is_asked_per_host() {
    let mut rig = Rig::new().await;
    rig.device("dev-1", &token_a(), approvals());
    rig.elig.allow(WORK, "dev-1"); // may answer kobe, not sendai
    rig.begin().await;
    rig.ask(&tag(1), 1, at(0)).await;
    rig.step(at(31)).await;
    assert!(rig.posts().await.is_empty(), "{:#?}", rig.posts().await);
    assert_eq!(rig.waiting("dev-1"), (vec![], 0));

    rig.feed(approval_frame(WORK, &tag(2), 1), at(40)).await;
    rig.step(at(71)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1, "{posts:#?}");
    assert_eq!(title(&posts[0]), "Approval · kobe");
}

#[tokio::test]
async fn a_phone_without_the_approvals_capability_is_never_told_and_never_counts_one() {
    let mut rig = Rig::new().await;
    // Both are accepted by the host; only one can decode the kind.
    rig.device("dev-old", &token_a(), PushCapabilities::default());
    rig.elig.allow(PERSONAL, "dev-old");
    rig.eligible_device("dev-new", &token_b());
    rig.begin().await;

    rig.ask(&tag(1), 1, at(0)).await;
    rig.step(at(31)).await;
    assert_eq!(
        rig.posts_to(&token_b()).await.len(),
        1,
        "the control is pushed"
    );
    assert!(
        rig.posts_to(&token_a()).await.is_empty(),
        "an older phone cannot decode the kind: {:#?}",
        rig.posts().await
    );
    assert_eq!(rig.waiting("dev-old"), (vec![], 0));
    assert!(rig.sent_log("dev-old").is_empty());
    assert_eq!(rig.approvals_waiting("dev-new").len(), 1);

    // Nor does its end say anything to it.
    rig.answer(&tag(1), at(60)).await;
    assert!(rig.posts_to(&token_a()).await.is_empty());
}

#[tokio::test]
async fn what_is_pushed_what_is_listed_and_the_badge_always_agree() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.device("dev-2", &token_b(), approvals()); // not accepted
    rig.device("dev-3", &token_c(), PushCapabilities::default()); // cannot decode it
    rig.elig.allow(PERSONAL, "dev-3");
    rig.begin().await;

    // A Mother job waits too (counted by everyone, pushed at 120 s), and an approval.
    rig.feed(
        jobs_frame(PERSONAL, vec![job_json("3f9a1c2e", at(0))]),
        at(0),
    )
    .await;
    rig.ask(&tag(1), 1, at(0)).await;
    rig.step(at(31)).await;

    let a = rig.posts_to(&token_a()).await;
    assert_eq!(a.len(), 1, "{a:#?}");
    assert_eq!(data_kind(&a[0]), "approval");
    let (items, badge) = rig.waiting("dev-1");
    assert_eq!(badge, 2, "the job and the approval: {items:?}");
    assert_eq!(
        a[0]["badge"], badge,
        "the alert's badge is the listed badge"
    );
    assert!(items.iter().any(|i| i.kind == PushKind::Approval));
    assert_eq!(
        items
            .iter()
            .find(|i| i.kind == PushKind::Approval)
            .unwrap()
            .item_ref,
        a[0]["collapse_id"].as_str().unwrap(),
        "the listed item is the notification's slot"
    );
    for dev in ["dev-2", "dev-3"] {
        let (items, badge) = rig.waiting(dev);
        assert_eq!(badge, 1, "{dev}: only the job counts: {items:?}");
        assert!(items.iter().all(|i| i.kind == PushKind::Mother), "{dev}");
    }
    assert!(rig.posts_to(&token_b()).await.is_empty());
    assert!(rig.posts_to(&token_c()).await.is_empty());

    // At 120 s the job's own alert goes to everyone, each with that device's own badge.
    rig.step(at(120)).await;
    for (dev, token) in [
        ("dev-1", token_a()),
        ("dev-2", token_b()),
        ("dev-3", token_c()),
    ] {
        let (_, badge) = rig.waiting(dev);
        let mother = only_kind(&rig.posts_to(&token).await, "mother");
        assert_eq!(mother.len(), 1, "{dev}");
        assert_eq!(mother[0]["badge"], badge, "{dev}");
    }
}

#[tokio::test]
async fn a_device_that_stops_being_eligible_before_the_grace_ends_is_not_pushed() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;
    rig.ask(&tag(1), 1, at(0)).await;
    rig.step(at(20)).await;
    rig.elig.revoke(PERSONAL, "dev-1"); // the host no longer accepts it, or it lost Act
    rig.step(at(31)).await;
    rig.step(at(120)).await;
    assert!(rig.posts().await.is_empty(), "{:#?}", rig.posts().await);
    assert_eq!(rig.waiting("dev-1"), (vec![], 0));
}

#[tokio::test]
async fn a_device_that_stops_being_eligible_after_its_alert_has_it_replaced_silently() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;
    rig.ask(&tag(1), 1, at(0)).await;
    rig.step(at(31)).await;
    let collapse = rig.posts().await[0]["collapse_id"]
        .as_str()
        .unwrap()
        .to_string();

    rig.elig.revoke(PERSONAL, "dev-1");
    rig.step(at(40)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 2, "{posts:#?}");
    assert_approval_withdrawal(
        &posts[1],
        &collapse,
        "Approval · sendai",
        "Claudia no longer needs you",
    );
    assert_eq!(posts[1]["badge"], 0);
}

#[tokio::test]
async fn with_the_approvals_switch_off_nothing_is_sent_and_it_is_in_no_badge_or_summary() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-on", &token_a());
    rig.eligible_device("dev-off", &token_b());
    let mut prefs = PushPrefs::default();
    prefs.kinds.approval = false;
    rig.set_prefs("dev-off", prefs);
    rig.begin().await;

    // A Mother job is waiting too, so that both devices have a Summary to be sent.
    rig.feed(
        jobs_frame(PERSONAL, vec![job_json("3f9a1c2e", at(0))]),
        at(0),
    )
    .await;
    rig.ask(&tag(1), 1, at(0)).await;
    rig.step(at(31)).await;
    assert_eq!(
        rig.posts_to(&token_a()).await.len(),
        1,
        "the control is pushed"
    );
    assert!(rig.posts_to(&token_b()).await.is_empty());
    let (items, badge) = rig.waiting("dev-off");
    assert_eq!(badge, 1, "only the job: {items:?}");
    assert!(items.iter().all(|i| i.kind == PushKind::Mother));
    assert_eq!(rig.waiting("dev-on").1, 2);

    // The 17:30 summary counts the approval only for the device that has it on.
    let evening = t0() + Duration::hours(7) + Duration::minutes(30);
    rig.step(evening).await;
    let summary_of = |posts: Vec<Value>| -> Value {
        let mut s = only_kind(&posts, "summary");
        assert_eq!(s.len(), 1, "{posts:#?}");
        s.remove(0)
    };
    let on = summary_of(rig.posts_to(&token_a()).await);
    assert!(body(&on).starts_with("2 items · 2 on sendai"), "{on}");
    assert_eq!(on["badge"], 2);
    let off = summary_of(rig.posts_to(&token_b()).await);
    assert!(body(&off).starts_with("1 item · 1 on sendai"), "{off}");
    assert_eq!(off["badge"], 1);
}

#[tokio::test]
async fn a_request_no_device_may_answer_is_not_pushed_listed_or_counted_anywhere() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;
    // The satellite's gate is closed (switch off, session kept on the Mac, protected repo, ...).
    let closed = stamped_frame(Some(PERSONAL), &tag(1), 1, false, None, None);
    rig.feed(closed, at(0)).await;
    for t in [31, 120, 900] {
        rig.step(at(t)).await;
    }
    assert!(rig.posts().await.is_empty());
    assert_eq!(rig.waiting("dev-1"), (vec![], 0));
    assert!(rig.sent_log("dev-1").is_empty());
}

#[tokio::test]
async fn a_gate_that_closes_inside_the_grace_means_nothing_is_sent() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;
    rig.ask(&tag(1), 1, at(0)).await;
    // The operator switched "Approvals from devices" off at 20 s; the request is still held.
    rig.feed(
        stamped_frame(Some(PERSONAL), &tag(1), 1, false, None, None),
        at(20),
    )
    .await;
    rig.step(at(31)).await;
    rig.step(at(120)).await;
    assert!(rig.posts().await.is_empty());
    assert_eq!(rig.waiting("dev-1"), (vec![], 0));
}

#[tokio::test]
async fn a_gate_that_closes_after_the_alert_replaces_it_silently() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;
    rig.ask(&tag(1), 1, at(0)).await;
    rig.step(at(31)).await;
    let collapse = rig.posts().await[0]["collapse_id"]
        .as_str()
        .unwrap()
        .to_string();
    // The request is still held, but no device may answer it any more.
    rig.feed(
        stamped_frame(Some(PERSONAL), &tag(1), 1, false, None, None),
        at(60),
    )
    .await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 2, "{posts:#?}");
    assert_approval_withdrawal(
        &posts[1],
        &collapse,
        "Approval · sendai",
        "Claudia no longer needs you",
    );
    assert_eq!(rig.waiting("dev-1").1, 0);
}

#[tokio::test]
async fn a_request_on_the_primarys_own_focus_is_ignored() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    // Even a device that may answer for every host cannot answer the primary's own.
    rig.elig.allow("tokyo", "dev-1");
    rig.begin().await;
    rig.feed(
        stamped_frame(None, &tag(1), 1, true, Some(AgentClass::Claudia), None),
        at(0),
    )
    .await;
    rig.step(at(31)).await;
    rig.step(at(300)).await;
    assert!(rig.posts().await.is_empty());
    assert_eq!(rig.waiting("dev-1"), (vec![], 0));
}

#[tokio::test]
async fn without_an_eligibility_nothing_is_eligible_for_anyone() {
    let mut rig = Rig::without_eligibility().await;
    rig.device("dev-1", &token_a(), approvals());
    rig.begin().await;
    rig.ask(&tag(1), 1, at(0)).await;
    rig.step(at(31)).await;
    rig.step(at(300)).await;
    assert!(rig.posts().await.is_empty());
    assert_eq!(rig.waiting("dev-1"), (vec![], 0));
}

// ═════════════════════════════════════════════════════════════════════════════
// Interruption shaping: attached, quiet re-ask, one slot per session
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_device_attached_to_the_session_with_cards_is_not_alerted_but_counts_it() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;
    rig.elig.attach("dev-1", PERSONAL, &tag(1));

    rig.ask(&tag(1), 1, at(0)).await;
    rig.step(at(31)).await;
    rig.step(at(300)).await;
    assert!(rig.posts().await.is_empty(), "{:#?}", rig.posts().await);
    let (items, badge) = rig.waiting("dev-1");
    assert_eq!(badge, 1, "the badge still counts it");
    assert_eq!(items.len(), 1);
    assert!(
        rig.sent_log("dev-1")
            .iter()
            .all(|e| e.outcome != PushOutcome::DeliveredToApple),
        "{:#?}",
        rig.sent_log("dev-1")
    );

    // Its end only corrects the badge: no title, no "no longer needs you".
    rig.answer(&tag(1), at(400)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1, "{posts:#?}");
    assert_badge_only(&posts[0], 0);
    assert!(rig
        .sent_log("dev-1")
        .iter()
        .all(|e| e.outcome != PushOutcome::Withdrawn));
}

#[tokio::test]
async fn attachment_is_judged_when_the_approval_comes_due_and_per_device() {
    // Attached early, gone by the time it is due: alerted.
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;
    rig.ask(&tag(1), 1, at(0)).await;
    rig.elig.attach("dev-1", PERSONAL, &tag(1));
    rig.step(at(10)).await;
    rig.elig.detach("dev-1", PERSONAL, &tag(1));
    rig.step(at(20)).await;
    rig.step(at(31)).await;
    assert_eq!(rig.posts().await.len(), 1);

    // Another device that is not attached is alerted while the attached one is not.
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.eligible_device("dev-2", &token_b());
    rig.begin().await;
    rig.elig.attach("dev-1", PERSONAL, &tag(1));
    rig.ask(&tag(1), 1, at(0)).await;
    rig.step(at(31)).await;
    assert!(rig.posts_to(&token_a()).await.is_empty());
    assert_eq!(rig.posts_to(&token_b()).await.len(), 1);
    // Attached to a different session does not suppress this one.
    rig.ask(&tag(2), 1, at(40)).await;
    rig.step(at(71)).await;
    assert_eq!(
        rig.posts_to(&token_a()).await.len(),
        1,
        "tag 2 alerts dev-1"
    );
    assert_eq!(rig.posts_to(&token_b()).await.len(), 2);

    // Attaching after the alert went out does not take it back.
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;
    rig.ask(&tag(1), 1, at(0)).await;
    rig.step(at(31)).await;
    rig.elig.attach("dev-1", PERSONAL, &tag(1));
    rig.step(at(40)).await;
    rig.answer(&tag(1), at(50)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 2, "{posts:#?}");
    assert!(has_text(&posts[1]), "it had a notification to replace");
}

/// Ask at 0 s, alert at 31 s, answered at 60 s.
async fn alerted_then_answered() -> (Rig, String) {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;
    rig.ask(&tag(1), 1, at(0)).await;
    rig.step(at(31)).await;
    rig.answer(&tag(1), at(60)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 2, "{posts:#?}");
    assert_eq!(posts[0]["interruption_level"], "time-sensitive");
    let collapse = posts[0]["collapse_id"].as_str().unwrap().to_string();
    (rig, collapse)
}

#[tokio::test]
async fn a_session_that_asks_again_within_two_minutes_updates_its_notification_silently() {
    let (rig, collapse) = alerted_then_answered().await;
    // Asks again at 90 s; its alert is due at 120 s, 89 s after the audible one (sent at 31 s).
    rig.ask(&tag(1), 1, at(90)).await;
    rig.step(at(119)).await;
    assert_eq!(rig.posts().await.len(), 2);
    rig.step(at(121)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 3, "{posts:#?}");
    let p = &posts[2];
    assert_approval_request(p);
    assert_eq!(p["interruption_level"], "passive", "{p}");
    assert_eq!(title(p), "Approval · sendai");
    assert_eq!(
        body(p),
        "Claudia is waiting for your approval",
        "the same text"
    );
    assert_eq!(p["collapse_id"], collapse.as_str(), "in the same slot");
    assert!(p["data"].get("resolved").is_none(), "{p}");
}

#[tokio::test]
async fn a_session_that_asks_again_after_two_minutes_is_time_sensitive_again_in_the_same_slot() {
    let (rig, collapse) = alerted_then_answered().await;
    rig.ask(&tag(1), 1, at(150)).await;
    rig.step(at(181)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 3, "{posts:#?}");
    assert_approval_alert(
        &posts[2],
        at(181),
        "Approval · sendai",
        "Claudia is waiting for your approval",
    );
    assert_eq!(posts[2]["collapse_id"], collapse.as_str());
}

#[tokio::test]
async fn a_silent_re_ask_does_not_restart_the_two_minute_window() {
    let (rig, _) = alerted_then_answered().await;
    rig.ask(&tag(1), 1, at(90)).await;
    rig.step(at(121)).await; // passive
    rig.answer(&tag(1), at(130)).await;
    // Asks a third time at 140 s: sent at 171 s, 140 s after the last AUDIBLE alert.
    rig.ask(&tag(1), 1, at(140)).await;
    rig.step(at(171)).await;
    let posts = rig.posts().await;
    let last = posts.last().unwrap();
    assert_eq!(
        last["interruption_level"], "time-sensitive",
        "the passive delivery is not an alert: {posts:#?}"
    );
}

#[tokio::test]
async fn the_quiet_re_ask_is_per_session() {
    let (rig, collapse) = alerted_then_answered().await;
    rig.ask(&tag(2), 1, at(90)).await;
    rig.step(at(121)).await;
    let posts = rig.posts().await;
    let last = posts.last().unwrap();
    assert_eq!(last["interruption_level"], "time-sensitive", "{last}");
    assert_ne!(last["collapse_id"], collapse.as_str(), "its own slot");
}

// ═════════════════════════════════════════════════════════════════════════════
// Quiet hours and bursts
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn quiet_hours_hold_an_approval_and_the_morning_summary_counts_it() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    // Quiet from 09:00 to 10:05 UTC: the scenario's 10:00 is inside it.
    let prefs = PushPrefs {
        quiet: QuietHours {
            start: "09:00".into(),
            end: "10:05".into(),
            enabled: true,
        },
        ..PushPrefs::default()
    };
    rig.set_prefs("dev-1", prefs);
    rig.begin().await;

    rig.ask(&tag(1), 1, at(0)).await; // 10:00:15
    rig.step(at(31)).await;
    assert!(rig.posts().await.is_empty(), "held, not sent");
    let log = rig.sent_log("dev-1");
    assert_eq!(log.len(), 1, "{log:#?}");
    assert_eq!(
        (log[0].outcome, log[0].kind.as_str()),
        (PushOutcome::HeldQuietHours, "approval")
    );

    // 10:05: quiet hours end; one Summary counts the approval; it is never sent on its own.
    rig.step(t0() + secs(300)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1, "{posts:#?}");
    assert_eq!(data_kind(&posts[0]), "summary");
    assert_eq!(title(&posts[0]), "Waiting for you");
    assert_eq!(body(&posts[0]), "1 item · 1 on sendai · oldest 4 min");
    assert_eq!(posts[0]["badge"], 1);
    rig.step(t0() + secs(900)).await;
    assert_eq!(rig.posts().await.len(), 1);

    // Its end has no notification to replace: a badge-only correction.
    rig.answer(&tag(1), t0() + secs(1200)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 2, "{posts:#?}");
    assert_badge_only(&posts[1], 0);
}

#[tokio::test]
async fn an_approval_alerts_on_its_own_beside_a_burst_summary_that_covers_only_the_other_items() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;

    let jobs: Vec<MotherJob> = (1..=4)
        .map(|n| job_json(&format!("aaaa000{n}"), at(0)))
        .collect();
    rig.feed(jobs_frame(PERSONAL, jobs), at(0)).await;
    // The approval comes due at 120 s too.
    rig.ask(&tag(1), 1, at(90)).await;
    rig.step(at(119)).await;
    assert!(rig.posts().await.is_empty());
    rig.step(at(120)).await;

    let posts = rig.posts().await;
    assert_eq!(
        posts.len(),
        2,
        "one Summary and one approval alert: {posts:#?}"
    );
    assert_eq!(only_kind(&posts, "summary").len(), 1);
    assert!(
        only_kind(&posts, "mother").is_empty(),
        "no individual job alert"
    );
    let approval = only_kind(&posts, "approval");
    assert_eq!(approval.len(), 1);
    assert_approval_alert(
        &approval[0],
        at(120),
        "Approval · sendai",
        "Claudia is waiting for your approval",
    );
    for p in &posts {
        assert_eq!(p["badge"], 5, "four jobs and the approval: {p}");
    }
    let log = rig.sent_log("dev-1");
    let coalesced: Vec<&PushSentEntry> = log
        .iter()
        .filter(|e| e.outcome == PushOutcome::Coalesced)
        .collect();
    assert_eq!(coalesced.len(), 4, "{log:#?}");
    assert!(
        coalesced.iter().all(|e| e.kind == "mother"),
        "the Summary covers only the Mother items: {log:#?}"
    );
}

#[tokio::test]
async fn an_approval_does_not_make_three_jobs_a_burst() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;
    let jobs: Vec<MotherJob> = (1..=3)
        .map(|n| job_json(&format!("aaaa000{n}"), at(0)))
        .collect();
    rig.feed(jobs_frame(PERSONAL, jobs), at(0)).await;
    rig.ask(&tag(1), 1, at(90)).await;
    rig.step(at(120)).await;
    let posts = rig.posts().await;
    let mut kinds: Vec<&str> = posts.iter().map(data_kind).collect();
    kinds.sort();
    assert_eq!(
        kinds,
        vec!["approval", "mother", "mother", "mother"],
        "each on its own, no Summary: {posts:#?}"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// Level, expiry, the extension
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn mutable_content_is_false_for_every_approval_push_even_for_a_device_with_the_extension() {
    let mut rig = Rig::new().await;
    rig.device(
        "dev-1",
        &token_a(),
        PushCapabilities {
            nse: true,
            nse_withdraw: true,
            approvals: true,
        },
    );
    rig.elig.allow(PERSONAL, "dev-1");
    rig.begin().await;

    // A Mother job: the control, which the extension DOES run for.
    rig.feed(
        jobs_frame(PERSONAL, vec![job_json("3f9a1c2e", at(0))]),
        at(0),
    )
    .await;
    // An alert and its replacement.
    rig.ask(&tag(1), 1, at(0)).await;
    rig.step(at(31)).await;
    rig.answer(&tag(1), at(60)).await;
    // A badge-only push, from a session the device is attached to.
    rig.elig.attach("dev-1", PERSONAL, &tag(2));
    rig.ask(&tag(2), 1, at(130)).await;
    rig.step(at(165)).await;
    rig.answer(&tag(2), at(170)).await;
    rig.step(at(200)).await;

    let posts = rig.posts().await;
    let approval = only_kind(&posts, "approval");
    assert_eq!(
        approval.len(),
        3,
        "alert, replacement, badge-only: {posts:#?}"
    );
    assert!(has_text(&approval[0]) && has_text(&approval[1]) && !has_text(&approval[2]));
    for p in &approval {
        assert_eq!(p["mutable_content"], false, "{p}");
    }
    let mother = only_kind(&posts, "mother");
    assert_eq!(mother.len(), 1, "{posts:#?}");
    assert_eq!(
        mother[0]["mutable_content"], true,
        "the control: this device's extension runs for a job"
    );
}

/// One session that holds a request, and the title its notification must carry.
struct Session {
    host: &'static str,
    n: u32,
    agent: AgentClass,
    repo: Option<(&'static str, &'static str)>,
    title: &'static str,
    body: &'static str,
}

#[tokio::test]
async fn every_approval_text_the_engine_sends_conforms_and_a_repository_only_where_the_rule_allows()
{
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.elig.allow(WORK, "dev-1");
    rig.begin().await;

    let sessions = [
        Session {
            host: PERSONAL,
            n: 1,
            agent: AgentClass::Mother,
            repo: Some(("nostromo", "thehammer")),
            title: "Approval · sendai · nostromo",
            body: "Mother is waiting for your approval",
        },
        Session {
            host: PERSONAL,
            n: 2,
            agent: AgentClass::Other,
            repo: Some(("admin-portal", "Carefeed")),
            title: "Approval · sendai",
            body: "A session is waiting for your approval",
        },
        Session {
            host: WORK,
            n: 3,
            agent: AgentClass::Perri,
            repo: Some(("nostromo", "thehammer")),
            title: "Approval · kobe",
            body: "Perri is waiting for your approval",
        },
        Session {
            host: PERSONAL,
            n: 4,
            agent: AgentClass::Teri,
            repo: None,
            title: "Approval · sendai",
            body: "Teri is waiting for your approval",
        },
    ];
    for s in &sessions {
        rig.engine.ingest(
            stamped_frame(Some(s.host), &tag(s.n), 1, true, Some(s.agent), s.repo),
            at(0),
        );
    }
    rig.step(at(31)).await;

    let posts = rig.posts().await;
    assert_eq!(posts.len(), 4, "{posts:#?}");
    let mut got: Vec<(String, String)> = posts
        .iter()
        .map(|p| (title(p).to_string(), body(p).to_string()))
        .collect();
    got.sort();
    let mut want: Vec<(String, String)> = sessions
        .iter()
        .map(|s| (s.title.to_string(), s.body.to_string()))
        .collect();
    want.sort();
    assert_eq!(got, want);
    let ctx = VocabContext {
        hosts: vec![PERSONAL.into(), WORK.into()],
        repos: vec!["nostromo".into()],
    };
    for p in &posts {
        assert_approval_request(p);
        assert!(conforms(title(p), &ctx).is_ok(), "{p}");
        assert!(conforms(body(p), &ctx).is_ok(), "{p}");
        let text = p.to_string();
        for never in ["admin-portal", "Carefeed", "thehammer"] {
            assert!(!text.contains(never), "{never} reached the relay: {p}");
        }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// A restart, a satellite that goes away, the per-host cap
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn after_a_primary_restart_an_approval_already_waiting_is_counted_but_not_pushed() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    // A fresh engine has heard from nobody: the device's baseline, then the first frame ever
    // heard from the satellite is an approval that was already waiting.
    rig.step(t0()).await;
    rig.feed(approval_frame(PERSONAL, &tag(1), 1), t0() + secs(5))
        .await;
    for t in [35, 60, 300] {
        rig.step(t0() + secs(t)).await;
    }
    assert!(rig.posts().await.is_empty(), "{:#?}", rig.posts().await);
    let (items, badge) = rig.waiting("dev-1");
    assert_eq!((items.len(), badge), (1, 1), "but it counts");
    assert_eq!(items[0].kind, PushKind::Approval);

    // Its end only corrects the badge.
    rig.answer(&tag(1), t0() + secs(400)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1, "{posts:#?}");
    assert_badge_only(&posts[0], 0);
}

#[tokio::test]
async fn an_approval_within_the_seed_window_of_first_hearing_from_the_host_is_not_pushed() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await; // the host is first heard at t0
    let early = t0() + APPROVAL_SEED_WINDOW - secs(3);
    rig.feed(approval_frame(PERSONAL, &tag(1), 1), early).await;
    rig.step(early + secs(31)).await;
    rig.step(early + secs(300)).await;
    assert!(rig.posts().await.is_empty(), "{:#?}", rig.posts().await);
    assert_eq!(rig.waiting("dev-1").1, 1, "counted");

    // The contrast: the same request a little later is pushed (the other tests' timeline).
    rig.feed(approval_frame(PERSONAL, &tag(2), 1), at(0)).await;
    rig.step(at(31)).await;
    assert_eq!(
        rig.posts().await.len(),
        1,
        "only the second session is pushed"
    );
}

#[tokio::test]
async fn a_satellite_that_is_gone_and_silent_takes_its_approvals_with_it() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.elig.allow(WORK, "dev-1");
    rig.begin().await;
    // kobe stays connected (the primary's host list says so); sendai does not.
    rig.engine.ingest(hosts_frame(&[WORK], t0()), t0());
    rig.ask(&tag(1), 1, at(0)).await;
    rig.feed(approval_frame(WORK, &tag(2), 1), at(0)).await;
    rig.step(at(31)).await;
    assert_eq!(rig.posts().await.len(), 2);
    assert_eq!(rig.waiting("dev-1").1, 2);

    // Well past ten minutes of silence.
    let later = at(700);
    rig.engine.housekeeping(None, later);
    rig.step(later).await;
    let (items, badge) = rig.waiting("dev-1");
    assert_eq!(badge, 1, "sendai's request is forgotten: {items:?}");
    assert!(items.iter().all(|i| i.host == WORK), "{items:?}");
    // Its notification was replaced, with the corrected badge.
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 3, "{posts:#?}");
    assert_eq!(posts[2]["badge"], 1);
    assert_eq!(posts[2]["data"]["host"], PERSONAL);
    assert_eq!(posts[2]["data"]["resolved"], true);
}

#[tokio::test]
async fn a_host_holds_at_most_sixty_four_approvals_and_the_oldest_makes_room() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.elig.allow(WORK, "dev-1");
    rig.begin().await;
    for n in 0..65u32 {
        rig.engine
            .ingest(approval_frame(PERSONAL, &tag(n), 1), at(i64::from(n)));
    }
    rig.engine
        .ingest(approval_frame(WORK, &tag(1000), 1), at(70));

    let items = rig.approvals_waiting("dev-1");
    let on_personal: Vec<&PushWaitingItem> = items.iter().filter(|i| i.host == PERSONAL).collect();
    assert_eq!(on_personal.len(), 64, "a ceiling per host");
    assert_eq!(
        items.iter().filter(|i| i.host == WORK).count(),
        1,
        "another host's room is its own"
    );
    // Which one is gone: the oldest. (The eligible device learns each session's tag.)
    let mut tags = BTreeSet::new();
    for i in &on_personal {
        tags.insert(rig.detail("dev-1", &i.item_ref).tag.expect("a tag"));
    }
    let want: BTreeSet<String> = (1..65u32).map(tag).collect();
    assert_eq!(tags, want, "the first session's item was evicted");
}

// ═════════════════════════════════════════════════════════════════════════════
// push_detail: never text, the tag only to a device that may answer
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn push_detail_for_an_approval_never_has_text_and_has_the_tag_only_for_an_eligible_device() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.device("dev-2", &token_b(), approvals()); // not accepted by the host
    rig.begin().await;

    // Everything that would let a decision show its first line: a personal host, a
    // personal owner, a named repository.
    rig.feed(
        stamped_frame(
            Some(PERSONAL),
            &tag(1),
            1,
            true,
            Some(AgentClass::Claudia),
            Some(("nostromo", "thehammer")),
        ),
        at(0),
    )
    .await;
    rig.step(at(31)).await;
    let item_ref = rig.approvals_waiting("dev-1")[0].item_ref.clone();

    // The eligible device: waiting, the host, the tag; no text.
    let d = rig.detail("dev-1", &item_ref);
    assert!(d.waiting, "{}", d.json);
    assert_eq!(d.item_ref, item_ref);
    assert_eq!(d.text, None, "{}", d.json);
    assert!(d.json.get("text").is_none(), "{}", d.json);
    assert_eq!(d.host.as_deref(), Some(PERSONAL));
    assert_eq!(d.tag, Some(tag(1)));

    // A device the host does not accept is answered as for a stale reference: it
    // agrees with `push_waiting`, which does not list the item for it either.
    let d = rig.detail("dev-2", &item_ref);
    assert!(!d.waiting, "{}", d.json);
    assert_eq!(
        (d.text.clone(), d.host.clone(), d.tag.clone()),
        (None, None, None)
    );
    assert!(
        d.json.get("tag").is_none() && d.json.get("host").is_none(),
        "{}",
        d.json
    );
    assert!(rig.approvals_waiting("dev-2").is_empty());
    assert!(
        !d.json.to_string().contains(&canary()),
        "the tag reached an ineligible device: {}",
        d.json
    );

    // The eligible device that loses the right to answer stops getting the item.
    rig.elig.revoke(PERSONAL, "dev-1");
    let d = rig.detail("dev-1", &item_ref);
    assert!(!d.waiting, "{}", d.json);
    assert_eq!((d.text, d.tag, d.host), (None, None, None));

    // Answered: not waiting, nothing else.
    rig.elig.allow(PERSONAL, "dev-1");
    rig.answer(&tag(1), at(60)).await;
    let d = rig.detail("dev-1", &item_ref);
    assert!(!d.waiting, "{}", d.json);
    assert_eq!((d.text, d.tag, d.host), (None, None, None));
    assert!(!d.json.to_string().contains(&canary()));
}

#[tokio::test]
async fn no_text_is_ever_returned_for_an_approval_whatever_the_host_class_or_owner() {
    for (host, repo) in [
        (PERSONAL, Some(("nostromo", "thehammer"))),
        (PERSONAL, Some(("admin-portal", "Carefeed"))),
        (PERSONAL, None),
        (WORK, Some(("nostromo", "thehammer"))),
        (WORK, None),
    ] {
        let mut rig = Rig::new().await;
        rig.device("dev-1", &token_a(), approvals());
        rig.elig.allow(host, "dev-1");
        rig.begin().await;
        rig.feed(
            stamped_frame(Some(host), &tag(1), 2, true, Some(AgentClass::Fred), repo),
            at(0),
        )
        .await;
        let item_ref = rig.approvals_waiting("dev-1")[0].item_ref.clone();
        let d = rig.detail("dev-1", &item_ref);
        assert!(d.waiting, "{host} {repo:?}");
        assert_eq!(d.text, None, "{host} {repo:?}: {}", d.json);
        assert_eq!(d.tag, Some(tag(1)), "{host} {repo:?}");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// Perri round 1: a satellite's reconnect, the episode, the caps, `session_shared`
// ═════════════════════════════════════════════════════════════════════════════

/// A rig with one eligible device, its baseline taken, and `tag(1)` alerted at 31 s.
async fn alerted() -> Rig {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;
    rig.ask(&tag(1), 1, at(0)).await;
    rig.step(at(31)).await;
    assert_eq!(rig.posts().await.len(), 1);
    rig
}

fn audible(posts: &[Value]) -> usize {
    posts
        .iter()
        .filter(|p| p["interruption_level"] == "time-sensitive")
        .count()
}

/// The uplink of `PERSONAL` drops at `t`.
async fn uplink_drops(rig: &Rig, t: i64) {
    rig.elig.uplink_drops(PERSONAL);
    rig.engine.ingest(hosts_frame(&[WORK], at(t)), at(t));
    rig.step(at(t)).await;
}

/// The uplink is back at `t` (settled, its tags and report republished); the satellite
/// replays what it holds when `still_held`.
async fn uplink_returns(rig: &Rig, t: i64, still_held: bool) {
    rig.engine
        .ingest(hosts_frame(&[WORK, PERSONAL], at(t)), at(t));
    rig.elig.uplink_settles(PERSONAL);
    if still_held {
        rig.feed(approval_frame(PERSONAL, &tag(1), 1), at(t)).await;
    } else {
        rig.step(at(t)).await;
    }
}

#[tokio::test]
async fn a_two_second_uplink_drop_after_the_alert_sends_nothing_at_all() {
    let rig = alerted().await;
    uplink_drops(&rig, 300).await;
    rig.step(at(301)).await;
    uplink_returns(&rig, 302, true).await;
    for t in [303, 330, 600, 900] {
        rig.step(at(t)).await;
    }
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1, "the alert only: {posts:#?}");
}

#[tokio::test]
async fn an_uplink_flapping_every_five_seconds_for_ten_minutes_is_one_alert_and_nothing_else() {
    let mut rig = alerted().await;
    let mut t = 300;
    while t < 900 {
        uplink_drops(&rig, t).await;
        uplink_returns(&rig, t + 2, true).await;
        // Counted all the while.
        assert_eq!(rig.waiting("dev-1").1, 1);
        t += 5;
    }
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1, "{} posts", posts.len());
    assert_eq!(audible(&posts), 1);
}

#[tokio::test]
async fn an_eligibility_that_flaps_while_connected_is_bounded_by_the_caps() {
    // The cap bounds the badge-only corrections a flap causes (a new request is never capped): the session is unshared and reshared
    // every five seconds (kept, then un-kept) for ten minutes.
    let rig = alerted().await;
    let mut t = 300;
    while t < 900 {
        rig.elig.unshare(PERSONAL, &tag(1));
        rig.step(at(t)).await;
        rig.elig.reshare(PERSONAL, &tag(1));
        rig.step(at(t + 2)).await;
        t += 5;
    }
    let posts = rig.posts().await;
    // The alert, the one withdrawal of the delivered notification, then at most the cap of
    // passive corrections per ten minutes (the window slides once over a 600 s run).
    assert_eq!(audible(&posts), 1, "never a second alert");
    assert!(
        posts.len() <= 2 + 2 * nostromo::push::schedule::SESSION_PASSIVE_CAP,
        "{} posts",
        posts.len()
    );
    assert!(
        posts.len() >= 3,
        "the cap is a ceiling, not a stop: {}",
        posts.len()
    );
}

#[tokio::test]
async fn a_mac_asleep_three_minutes_with_the_request_still_waiting_sends_nothing() {
    let mut rig = alerted().await;
    uplink_drops(&rig, 100).await;
    for t in [101, 150, 200, 279] {
        rig.step(at(t)).await;
        rig.engine.housekeeping(None, at(t));
    }
    // Still counted while it is away: counted, not pushed.
    assert_eq!(rig.waiting("dev-1").1, 1);
    uplink_returns(&rig, 280, true).await;
    rig.step(at(300)).await;
    assert_eq!(rig.posts().await.len(), 1);
    assert_eq!(rig.waiting("dev-1").1, 1);
}

#[tokio::test]
async fn a_mac_asleep_three_minutes_whose_request_was_answered_meanwhile_withdraws_once_on_return()
{
    let mut rig = alerted().await;
    let collapse = rig.posts().await[0]["collapse_id"]
        .as_str()
        .unwrap()
        .to_string();
    uplink_drops(&rig, 100).await;
    rig.step(at(250)).await;
    assert_eq!(rig.posts().await.len(), 1, "nothing while it is away");
    uplink_returns(&rig, 280, false).await;
    rig.answer(&tag(1), at(281)).await;
    rig.step(at(300)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 2, "{posts:#?}");
    assert_approval_withdrawal(
        &posts[1],
        &collapse,
        "Approval · sendai",
        "Claudia no longer needs you",
    );
    assert_eq!(posts[1]["badge"], 0);
    assert_eq!(rig.waiting("dev-1").1, 0);
}

#[tokio::test]
async fn a_mac_asleep_twelve_minutes_is_withdrawn_once_and_never_alerted_again_for_that_request() {
    let mut rig = alerted().await;
    uplink_drops(&rig, 100).await;
    // Past ten minutes of silence the engine forgets the host's items; the notification is
    // withdrawn, once, passively.
    for t in [400, 700, 701, 760] {
        rig.engine.housekeeping(None, at(t));
        rig.step(at(t)).await;
    }
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 2, "{posts:#?}");
    assert_eq!(posts[1]["data"]["resolved"], true);
    assert_eq!(rig.waiting("dev-1").1, 0);
    // The Mac wakes and replays the request: it re-enters the badge silently (D8: a host
    // heard for the first time after being forgotten has its held requests counted, not pushed).
    uplink_returns(&rig, 800, true).await;
    for t in [801, 840, 1000, 2000] {
        rig.step(at(t)).await;
    }
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 2, "nothing more: {posts:#?}");
    assert_eq!(audible(&posts), 1);
    assert_eq!(rig.waiting("dev-1").1, 1, "counted again, silently");
}

#[tokio::test]
async fn a_host_that_stays_connected_but_never_settles_is_withdrawn_once_at_ten_minutes() {
    let rig = alerted().await;
    // Connected (the host list says so) but its report and tags never come back.
    rig.elig.uplink_drops(PERSONAL);
    rig.engine
        .ingest(hosts_frame(&[WORK, PERSONAL], at(100)), at(100));
    for t in [100, 400, 699] {
        rig.step(at(t)).await;
    }
    assert_eq!(rig.posts().await.len(), 1);
    for t in [701, 702, 900, 1500] {
        rig.step(at(t)).await;
    }
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 2, "{posts:#?}");
    assert_eq!(posts[1]["data"]["resolved"], true);
}

#[tokio::test]
async fn a_new_request_after_the_old_one_was_answered_alerts_normally_even_across_a_reconnect() {
    let rig = alerted().await;
    rig.answer(&tag(1), at(40)).await;
    uplink_drops(&rig, 100).await;
    uplink_returns(&rig, 102, false).await;
    rig.ask(&tag(1), 1, at(200)).await;
    rig.step(at(231)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 3, "alert, withdrawal, a new alert: {posts:#?}");
    assert_eq!(audible(&posts), 2);
}

#[tokio::test]
async fn a_request_first_seen_while_its_host_is_away_is_not_pushed_until_it_settles() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;
    rig.elig.uplink_drops(PERSONAL);
    rig.feed(approval_frame(PERSONAL, &tag(1), 1), at(0)).await;
    rig.step(at(60)).await;
    assert!(rig.posts().await.is_empty());
    assert_eq!(rig.waiting("dev-1").1, 0, "unknown yet, so not counted");
    rig.elig.uplink_settles(PERSONAL);
    rig.step(at(61)).await;
    assert_eq!(rig.waiting("dev-1").1, 1);
}

#[tokio::test]
async fn a_session_not_shared_inside_the_grace_is_never_pushed() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;
    rig.ask(&tag(1), 1, at(0)).await;
    // `Keep on This Mac`: the host stops publishing the session; the satellite cannot send
    // a count of 0 for a kept session.
    rig.elig.unshare(PERSONAL, &tag(1));
    for t in [10, 31, 120, 600] {
        rig.step(at(t)).await;
    }
    assert!(rig.posts().await.is_empty(), "{:#?}", rig.posts().await);
    assert_eq!(rig.waiting("dev-1").1, 0);
}

#[tokio::test]
async fn a_session_not_shared_after_the_alert_is_withdrawn_and_gives_no_tag() {
    let mut rig = alerted().await;
    let item_ref = rig.approvals_waiting("dev-1")[0].item_ref.clone();
    assert_eq!(rig.detail("dev-1", &item_ref).tag, Some(tag(1)));
    rig.elig.unshare(PERSONAL, &tag(1));
    rig.step(at(60)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 2, "{posts:#?}");
    assert_eq!(posts[1]["data"]["resolved"], true);
    let d = rig.detail("dev-1", &item_ref);
    assert!(!d.waiting, "{}", d.json);
    assert_eq!(d.tag, None);
    assert!(!d.json.to_string().contains(&canary()));
}

#[tokio::test]
async fn while_the_host_is_away_the_item_waits_but_the_tag_is_not_given() {
    let mut rig = alerted().await;
    let item_ref = rig.approvals_waiting("dev-1")[0].item_ref.clone();
    uplink_drops(&rig, 100).await;
    let d = rig.detail("dev-1", &item_ref);
    assert!(d.waiting, "{}", d.json);
    assert_eq!(d.tag, None, "{}", d.json);
}

#[tokio::test]
async fn while_the_host_republishes_its_tags_the_item_waits_and_the_tag_is_not_given() {
    // Reconnected, the report is in (the device may answer) but the tags are not back.
    let mut rig = alerted().await;
    let item_ref = rig.approvals_waiting("dev-1")[0].item_ref.clone();
    rig.elig.uplink_republishing(PERSONAL);
    rig.step(at(100)).await;
    let d = rig.detail("dev-1", &item_ref);
    assert!(d.waiting, "{}", d.json);
    assert_eq!(d.tag, None, "{}", d.json);
    assert_eq!(rig.posts().await.len(), 1, "and nothing is sent");
    rig.elig.uplink_settles(PERSONAL);
    rig.step(at(101)).await;
    assert_eq!(rig.detail("dev-1", &item_ref).tag, Some(tag(1)));
    assert_eq!(rig.posts().await.len(), 1);
}

#[tokio::test]
async fn a_host_that_settles_after_the_withdrawal_does_not_re_alert_the_same_request() {
    // The host stays connected but unsettled past the 10-minute limit: the notification is
    // withdrawn once. When it settles with the very request still held (same start), the
    // device is not alerted again: the request returns with one passive update.
    let mut rig = alerted().await;
    rig.elig.uplink_drops(PERSONAL);
    rig.engine
        .ingest(hosts_frame(&[WORK, PERSONAL], at(100)), at(100));
    for t in [100, 701, 900] {
        rig.step(at(t)).await;
    }
    assert_eq!(rig.posts().await.len(), 2, "alert and one withdrawal");
    assert_eq!(rig.waiting("dev-1").1, 0);
    rig.elig.uplink_settles(PERSONAL);
    for t in [901, 960, 1500] {
        rig.step(at(t)).await;
    }
    let posts = rig.posts().await;
    // Perri round 3: the phone was told "no longer needs you", so the lock screen is
    // made true again with ONE passive update (never a second alert).
    assert_eq!(posts.len(), 3, "{posts:#?}");
    assert_eq!(audible(&posts), 1);
    assert_eq!(body(&posts[2]), "Claudia is waiting for your approval");
    assert_eq!(posts[2]["interruption_level"], "passive");
    assert_eq!(rig.waiting("dev-1").1, 1, "counted again");
}

// ═════════════════════════════════════════════════════════════════════════════
// Perri round 2: the cap never swallows a new request's one notification
// ═════════════════════════════════════════════════════════════════════════════

/// Posts that announce a request (text, not an end).
fn announcements(posts: &[Value]) -> Vec<&Value> {
    posts
        .iter()
        .filter(|p| has_text(p) && p["data"].get("resolved").is_none())
        .collect()
}

/// Posts that say a request ended, with text ("no longer needs you").
fn text_withdrawals(posts: &[Value]) -> Vec<&Value> {
    posts
        .iter()
        .filter(|p| has_text(p) && p["data"]["resolved"] == true)
        .collect()
}

#[tokio::test]
async fn six_answered_requests_then_a_seventh_left_waiting_is_announced_and_the_badge_is_true() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;
    let mut t = 0;
    for _ in 0..6 {
        rig.ask(&tag(1), 1, at(t)).await;
        rig.step(at(t + 31)).await;
        rig.answer(&tag(1), at(t + 32)).await;
        t += 35;
    }
    rig.ask(&tag(1), 1, at(t)).await;
    rig.step(at(t + 31)).await;
    let posts = rig.posts().await;
    assert_eq!(announcements(&posts).len(), 7, "{posts:#?}");
    let last = posts.last().unwrap();
    assert!(
        has_text(last) && last["data"].get("resolved").is_none(),
        "the last thing on the lock screen is the seventh's request: {last}"
    );
    assert_eq!(last["badge"], 1);
    assert_eq!(rig.waiting("dev-1").1, 1, "the engine's own badge");
}

#[tokio::test]
async fn a_request_every_40_seconds_for_ten_minutes_gets_exactly_one_post_each() {
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;
    for i in 0..15 {
        let t = i * 40;
        rig.ask(&tag(1), 1, at(t)).await;
        rig.step(at(t + 31)).await;
        rig.answer(&tag(1), at(t + 35)).await;
    }
    let posts = rig.posts().await;
    let announced = announcements(&posts).len();
    assert_eq!(announced, 15, "{posts:#?}");
    // Each announced request is withdrawn once; no end is said for one never announced.
    assert_eq!(text_withdrawals(&posts).len(), announced, "{posts:#?}");
    assert_eq!(posts.len(), 2 * announced, "nothing else: {posts:#?}");
}

#[tokio::test]
async fn an_unsettled_host_cannot_hold_another_hosts_items() {
    // The personal host never settles (a satellite with no acceptances store never reports):
    // it holds only its own items. A work-host item is counted and pushed as ever.
    let mut rig = Rig::new().await;
    rig.eligible_device("dev-1", &token_a());
    rig.begin().await;
    rig.elig.uplink_drops(PERSONAL);
    rig.feed(jobs_frame(WORK, vec![job_json("a", at(0))]), at(0))
        .await;
    rig.step(at(130)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 1, "the work host's item is pushed: {posts:#?}");
}

// ── a request that returns after its notification was withdrawn ──────────────
//
// What the lock screen says is never false; one buzz per request. When the host
// stays connected and the phone briefly loses the right to answer a request that
// still waits, the lock screen is told "no longer needs you"; when the request
// returns ONE passive in-place update says it is waiting again.

const NO_LONGER: &str = "Claudia no longer needs you";
const WAITING_AGAIN: &str = "Claudia is waiting for your approval";

/// What the lock screen of the phone says after `posts`: the last post that has
/// text (a badge-only post leaves the text alone).
fn lock_screen(posts: &[Value]) -> &str {
    posts
        .iter()
        .rev()
        .find(|p| has_text(p))
        .map(body)
        .unwrap_or("")
}

/// The last post's badge equals the engine's own count for the phone.
fn assert_badge_true(rig: &mut Rig, posts: &[Value]) {
    let engine = rig.waiting("dev-1").1;
    let last = posts.last().expect("a post");
    assert_eq!(
        last["badge"], engine,
        "the badge on the lock screen: {last}"
    );
}

/// A passive, in-place update whose text says the request waits.
fn assert_restore(p: &Value, collapse_id: &str, badge: u32) {
    assert_eq!(title(p), "Approval · sendai", "{p}");
    assert_eq!(body(p), WAITING_AGAIN, "{p}");
    assert_eq!(p["interruption_level"], "passive", "no sound: {p}");
    assert_eq!(p["collapse_id"], collapse_id, "in place: {p}");
    assert_eq!(p["badge"], badge, "{p}");
    assert!(p["data"].get("resolved").is_none(), "{p}");
}

#[tokio::test]
async fn a_request_kept_then_shared_again_says_it_is_waiting_again_once_and_silently() {
    let mut rig = alerted().await;
    rig.elig.unshare(PERSONAL, &tag(1));
    rig.step(at(60)).await;
    rig.step(at(90)).await;
    rig.elig.reshare(PERSONAL, &tag(1));
    rig.step(at(120)).await;
    rig.step(at(150)).await;
    rig.step(at(400)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 3, "alert, withdrawal, ONE update: {posts:#?}");
    let collapse = posts[0]["collapse_id"].as_str().unwrap().to_string();
    assert_approval_withdrawal(&posts[1], &collapse, "Approval · sendai", NO_LONGER);
    assert_eq!(posts[1]["badge"], 0);
    assert_restore(&posts[2], &collapse, 1);
    assert_eq!(audible(&posts), 1);
    assert_badge_true(&mut rig, &posts);
}

#[tokio::test]
async fn acceptance_removed_then_restored_says_it_is_waiting_again() {
    let mut rig = alerted().await;
    rig.elig.revoke(PERSONAL, "dev-1");
    rig.step(at(60)).await;
    rig.elig.allow(PERSONAL, "dev-1");
    rig.step(at(120)).await;
    rig.step(at(200)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 3, "{posts:#?}");
    assert_eq!(body(&posts[1]), NO_LONGER);
    assert_restore(&posts[2], posts[0]["collapse_id"].as_str().unwrap(), 1);
    assert_eq!(audible(&posts), 1);
    assert_badge_true(&mut rig, &posts);
}

#[tokio::test]
async fn the_switch_turned_off_then_on_leaves_the_lock_screen_true() {
    let mut rig = alerted().await;
    let mut prefs = PushPrefs::default();
    prefs.kinds.approval = false;
    rig.set_prefs("dev-1", prefs);
    rig.step(at(60)).await;
    rig.set_prefs("dev-1", PushPrefs::default());
    rig.step(at(120)).await;
    rig.step(at(200)).await;
    let posts = rig.posts().await;
    assert_eq!(audible(&posts), 1, "{posts:#?}");
    assert_eq!(
        lock_screen(&posts),
        if posts.len() == 1 || body(posts.last().unwrap()) == WAITING_AGAIN {
            body(&posts[0])
        } else {
            WAITING_AGAIN
        },
        "{posts:#?}"
    );
    assert_ne!(lock_screen(&posts), NO_LONGER, "{posts:#?}");
    assert_badge_true(&mut rig, &posts);
}

#[tokio::test]
async fn a_second_withdrawal_gets_its_own_one_update() {
    let rig = alerted().await;
    for (gone, back) in [(60, 90), (120, 150)] {
        rig.elig.unshare(PERSONAL, &tag(1));
        rig.step(at(gone)).await;
        rig.elig.reshare(PERSONAL, &tag(1));
        rig.step(at(back)).await;
        rig.step(at(back + 5)).await;
    }
    let posts = rig.posts().await;
    let bodies: Vec<&str> = posts.iter().map(body).collect();
    assert_eq!(
        bodies,
        [
            "Claudia is waiting for your approval",
            NO_LONGER,
            WAITING_AGAIN,
            NO_LONGER,
            WAITING_AGAIN
        ],
        "{posts:#?}"
    );
    assert_eq!(audible(&posts), 1);
}

#[tokio::test]
async fn a_request_back_after_more_than_ten_minutes_is_news_again_with_a_second_alert() {
    // Documented: the phone had been told "no longer needs you"; ten minutes
    // later the request is news again (the memory of the alert is pruned).
    let rig = alerted().await;
    rig.elig.unshare(PERSONAL, &tag(1));
    rig.step(at(60)).await;
    rig.step(at(300)).await;
    rig.step(at(700)).await;
    rig.elig.reshare(PERSONAL, &tag(1));
    rig.step(at(701)).await;
    rig.step(at(740)).await;
    let posts = rig.posts().await;
    assert_eq!(audible(&posts), 2, "{posts:#?}");
    assert_eq!(body(posts.last().unwrap()), WAITING_AGAIN, "{posts:#?}");
}

/// Flap the session's sharing every `period` seconds from 300 s for ten minutes;
/// `ends_shared` is where it stops. Returns the posts after a quiet 40 s.
async fn flap_ten_minutes(rig: &mut Rig, period: i64, ends_shared: bool) -> Vec<Value> {
    flap_for(rig, 600, period, ends_shared).await
}

/// [`flap_ten_minutes`] for `len` seconds.
async fn flap_for(rig: &mut Rig, len: i64, period: i64, ends_shared: bool) -> Vec<Value> {
    let mut t = 300;
    let mut shared = true;
    while t < 300 + len {
        shared = !shared;
        if shared {
            rig.elig.reshare(PERSONAL, &tag(1));
        } else {
            rig.elig.unshare(PERSONAL, &tag(1));
        }
        rig.step(at(t)).await;
        t += period;
    }
    if shared != ends_shared {
        if ends_shared {
            rig.elig.reshare(PERSONAL, &tag(1));
        } else {
            rig.elig.unshare(PERSONAL, &tag(1));
        }
        rig.step(at(t)).await;
        t += period;
    }
    // Stable from here: the lock screen settles.
    for dt in [5, 20, 40] {
        rig.step(at(t + dt)).await;
    }
    rig.posts().await
}

#[tokio::test]
async fn a_flap_every_five_seconds_for_ten_minutes_ending_shared_leaves_the_lock_screen_saying_waiting(
) {
    let mut rig = alerted().await;
    let posts = flap_ten_minutes(&mut rig, 5, true).await;
    assert_eq!(audible(&posts), 1, "zero additional audible: {posts:#?}");
    assert!(posts.len() <= 40, "bounded: {} posts", posts.len());
    assert_eq!(lock_screen(&posts), WAITING_AGAIN, "{posts:#?}");
    assert_badge_true(&mut rig, &posts);
    let last = posts.last().unwrap();
    assert!(
        has_text(last) && last["data"].get("resolved").is_none(),
        "the last post is the restore: {last}"
    );
}

#[tokio::test]
async fn a_flap_every_five_seconds_for_ten_minutes_ending_kept_leaves_the_lock_screen_saying_no_longer(
) {
    let mut rig = alerted().await;
    let posts = flap_ten_minutes(&mut rig, 5, false).await;
    assert_eq!(audible(&posts), 1, "{posts:#?}");
    assert!(posts.len() <= 40, "bounded: {} posts", posts.len());
    assert_eq!(lock_screen(&posts), NO_LONGER, "{posts:#?}");
    assert_badge_true(&mut rig, &posts);
}

#[tokio::test]
async fn with_the_budget_spent_a_flap_that_stops_shared_settles_on_waiting_and_kept_on_no_longer() {
    // Two minutes of flapping spends the session's budget (4 per 10 minutes); the
    // restore then waits until the request has stayed back 30 s, and the last post
    // still says what is true.
    let mut rig = alerted().await;
    let posts = flap_for(&mut rig, 120, 5, true).await;
    assert_eq!(audible(&posts), 1, "{posts:#?}");
    assert_eq!(lock_screen(&posts), WAITING_AGAIN, "{posts:#?}");
    assert_badge_true(&mut rig, &posts);
    let mut rig = alerted().await;
    let posts = flap_for(&mut rig, 120, 5, false).await;
    assert_eq!(audible(&posts), 1, "{posts:#?}");
    assert_eq!(lock_screen(&posts), NO_LONGER, "{posts:#?}");
    assert_badge_true(&mut rig, &posts);
}

// ── follow-ups: the Mac's switch, attached devices, quiet hours ──────────────

/// The satellite reports the session's request still held, but no device may answer it
/// (the Mac's "Approvals from devices" switch, the per-session device switch, steering).
async fn gate_closes(rig: &Rig, t: i64) {
    rig.feed(
        stamped_frame(
            Some(PERSONAL),
            &tag(1),
            1,
            false,
            Some(AgentClass::Claudia),
            None,
        ),
        at(t),
    )
    .await;
    rig.step(at(t)).await;
}

async fn gate_opens(rig: &Rig, t: i64) {
    rig.ask(&tag(1), 1, at(t)).await;
    rig.step(at(t)).await;
}

#[tokio::test]
async fn the_macs_switch_off_then_on_with_the_request_held_is_one_passive_update_not_a_second_alert(
) {
    // Alert at 31 s; no device may answer at 60 s; one may again at 200 s; held throughout.
    let mut rig = alerted().await;
    gate_closes(&rig, 60).await;
    gate_opens(&rig, 200).await;
    for t in [230, 260, 400, 700] {
        rig.step(at(t)).await;
    }
    let posts = rig.posts().await;
    assert_eq!(
        posts.len(),
        3,
        "alert, withdrawal, ONE passive update: {posts:#?}"
    );
    let collapse = posts[0]["collapse_id"].as_str().unwrap().to_string();
    assert_approval_withdrawal(&posts[1], &collapse, "Approval · sendai", NO_LONGER);
    assert_restore(&posts[2], &collapse, 1);
    assert_eq!(audible(&posts), 1, "zero additional audible: {posts:#?}");
    assert_badge_true(&mut rig, &posts);
}

#[tokio::test]
async fn a_switch_off_for_five_minutes_is_still_the_same_request() {
    let rig = alerted().await;
    gate_closes(&rig, 60).await;
    rig.step(at(200)).await;
    gate_opens(&rig, 360).await;
    rig.step(at(400)).await;
    rig.step(at(500)).await;
    let posts = rig.posts().await;
    assert_eq!(audible(&posts), 1, "{posts:#?}");
    assert_eq!(posts.len(), 3, "{posts:#?}");
    assert_eq!(body(&posts[2]), WAITING_AGAIN, "{posts:#?}");
    assert_eq!(posts[2]["interruption_level"], "passive");
}

#[tokio::test]
async fn the_per_session_switch_toggled_twice_gets_one_passive_update_each_time() {
    let rig = alerted().await;
    for (off, on) in [(60, 100), (160, 200)] {
        gate_closes(&rig, off).await;
        gate_opens(&rig, on).await;
        rig.step(at(on + 5)).await;
    }
    let posts = rig.posts().await;
    let bodies: Vec<&str> = posts.iter().map(body).collect();
    assert_eq!(
        bodies,
        [
            WAITING_AGAIN,
            NO_LONGER,
            WAITING_AGAIN,
            NO_LONGER,
            WAITING_AGAIN
        ],
        "{posts:#?}"
    );
    assert_eq!(audible(&posts), 1, "{posts:#?}");
}

#[tokio::test]
async fn a_switch_off_for_more_than_ten_minutes_is_news_again_by_the_documented_rule() {
    let rig = alerted().await;
    gate_closes(&rig, 60).await;
    rig.step(at(400)).await;
    gate_opens(&rig, 700).await;
    rig.step(at(740)).await;
    let posts = rig.posts().await;
    assert_eq!(audible(&posts), 2, "{posts:#?}");
}

#[tokio::test]
async fn a_request_that_ends_while_no_device_may_answer_does_not_make_the_next_one_a_return() {
    let rig = alerted().await;
    gate_closes(&rig, 60).await;
    // It is answered at the Mac while the gate is closed.
    rig.answer(&tag(1), at(100)).await;
    rig.step(at(100)).await;
    // A NEW request starts later in the same session: the 30 s grace, then a normal alert.
    gate_opens(&rig, 200).await;
    rig.step(at(220)).await;
    assert_eq!(audible(&rig.posts().await), 1, "not due yet");
    rig.step(at(231)).await;
    let posts = rig.posts().await;
    assert_eq!(
        audible(&posts),
        2,
        "the new request alerts normally: {posts:#?}"
    );
    assert_eq!(
        body(posts.last().unwrap()),
        "Claudia is waiting for your approval"
    );
}

#[tokio::test]
async fn no_restore_update_goes_to_a_device_attached_to_the_session_until_it_detaches() {
    let mut rig = alerted().await;
    rig.elig.attach("dev-1", PERSONAL, &tag(1));
    gate_closes(&rig, 60).await;
    gate_opens(&rig, 120).await;
    for t in [150, 300, 900] {
        rig.step(at(t)).await;
    }
    let posts = rig.posts().await;
    assert_eq!(
        posts.len(),
        2,
        "alert, withdrawal; no restore while attached: {posts:#?}"
    );
    assert_eq!(body(&posts[1]), NO_LONGER);
    assert_eq!(rig.waiting("dev-1").1, 1, "the badge still counts it");

    // It detaches while the request still waits: the lock screen becomes true, once.
    rig.elig.detach("dev-1", PERSONAL, &tag(1));
    rig.step(at(910)).await;
    rig.step(at(950)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 3, "{posts:#?}");
    assert_restore(&posts[2], posts[0]["collapse_id"].as_str().unwrap(), 1);
    assert_eq!(audible(&posts), 1);
    assert_badge_true(&mut rig, &posts);
}

#[tokio::test]
async fn a_request_that_ends_while_the_device_is_attached_sends_no_restore_on_detach() {
    let rig = alerted().await;
    rig.elig.attach("dev-1", PERSONAL, &tag(1));
    gate_closes(&rig, 60).await;
    gate_opens(&rig, 120).await;
    rig.answer(&tag(1), at(200)).await;
    rig.elig.detach("dev-1", PERSONAL, &tag(1));
    rig.step(at(210)).await;
    rig.step(at(300)).await;
    let posts = rig.posts().await;
    let restores = posts
        .iter()
        .filter(|p| body(p) == WAITING_AGAIN && p["interruption_level"] == "passive")
        .count();
    assert_eq!(restores, 0, "{posts:#?}");
}

#[tokio::test]
async fn the_restore_update_goes_out_during_quiet_hours_silently() {
    let mut rig = alerted().await;
    // Quiet from 09:00 to 12:00 UTC: the scenario's 10:00 is inside it. The alert was
    // sent before it began; the withdrawal and the restore are not held by it.
    rig.set_prefs(
        "dev-1",
        PushPrefs {
            quiet: QuietHours {
                start: "09:00".into(),
                end: "12:00".into(),
                enabled: true,
            },
            ..PushPrefs::default()
        },
    );
    gate_closes(&rig, 60).await;
    gate_opens(&rig, 120).await;
    rig.step(at(150)).await;
    let posts = rig.posts().await;
    assert_eq!(posts.len(), 3, "{posts:#?}");
    assert_restore(&posts[2], posts[0]["collapse_id"].as_str().unwrap(), 1);
}
