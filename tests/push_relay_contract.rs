//! The kind words the daemon sends the relay are kind words the relay accepts
//! (device approvals slice 2b, section 7 of the plan; P2b-9).
//!
//! The relay (`infra/push-relay`, job 2a) validates `data.kind` against a list
//! it keeps in `infra/push-relay/tests/fixtures/kinds.json`. The daemon decides
//! what it puts in `RelayData.kind`: the `as_str()` of every `PushKind` plus the
//! `summary` word of a Summary. A daemon that learns a new kind and forgets the
//! relay would have every push of that kind refused by the relay, silently, so
//! the two lists are held together here:
//!
//! * every `PushKind` the daemon has (an exhaustive `match`, so a new variant
//!   does not compile until it is listed here) and `summary` are in the relay's
//!   list;
//! * every kind word an engine actually posts, for each of the four kinds and a
//!   Summary, is in the relay's list (the words come from the live engine, not
//!   from the enumeration above).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};
use nostromo::config::PushConfig;
use nostromo::data::perri_queue::PrQueueItem;
use nostromo::ipc::peer::PeerTrust;
use nostromo::ipc::protocol::{ClientMsg, DecisionChoice, ServerMsg};
use nostromo::mother::MotherJob;
use nostromo::push::wire::{
    AgentClass, HostClass, Presence, PushCapabilities, PushEnvironment, PushKind,
};
use nostromo::push::{ApprovalEligibility, ConfigSource, Dispatched, PushEngine};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::mpsc;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// What the relay accepts, as job 2a committed it.
const RELAY_KINDS: &str = include_str!("../infra/push-relay/tests/fixtures/kinds.json");

fn relay_kinds() -> BTreeSet<String> {
    let list: Vec<String> = serde_json::from_str(RELAY_KINDS)
        .expect("kinds.json is a JSON array of strings (job 2a's fixture)");
    let unique: BTreeSet<String> = list.iter().cloned().collect();
    assert_eq!(
        unique.len(),
        list.len(),
        "kinds.json repeats a word: {list:?}"
    );
    unique
}

/// Every kind the daemon has. The `match` is exhaustive on purpose: adding a
/// `PushKind` variant stops this file compiling until the new kind is listed
/// (and so until someone decides whether the relay knows it).
fn every_push_kind() -> Vec<PushKind> {
    let mut all = Vec::new();
    for kind in [
        PushKind::Mother,
        PushKind::Decision,
        PushKind::Review,
        PushKind::Approval,
    ] {
        match kind {
            PushKind::Mother | PushKind::Decision | PushKind::Review | PushKind::Approval => {
                all.push(kind)
            }
        }
    }
    all
}

/// The kind words the daemon can put in `RelayData.kind`.
fn daemon_kind_words() -> BTreeSet<String> {
    let mut words: BTreeSet<String> = every_push_kind()
        .into_iter()
        .map(|k| k.as_str().to_string())
        .collect();
    words.insert("summary".to_string());
    words
}

#[test]
fn the_kind_words_are_the_ones_the_phone_and_the_relay_know_by_name() {
    // Pinned here so a rename of a word is a deliberate act on both sides.
    assert_eq!(PushKind::Mother.as_str(), "mother");
    assert_eq!(PushKind::Decision.as_str(), "decision");
    assert_eq!(PushKind::Review.as_str(), "review");
    assert_eq!(PushKind::Approval.as_str(), "approval");
}

#[test]
fn every_kind_word_the_daemon_can_send_is_in_the_relays_list() {
    let relay = relay_kinds();
    let missing: Vec<String> = daemon_kind_words().difference(&relay).cloned().collect();
    assert!(
        missing.is_empty(),
        "the daemon can send {missing:?} but infra/push-relay/tests/fixtures/kinds.json does not list it: \
         the relay would refuse every such push. Relay's list: {relay:?}"
    );
}

#[test]
fn the_approval_kind_in_particular_is_in_the_relays_list() {
    assert!(
        relay_kinds().contains("approval"),
        "job 2a's kinds.json must list `approval` before this daemon change can ship"
    );
}

// ── the words a live engine actually posts ───────────────────────────────────

struct AnswersEveryone;

impl ApprovalEligibility for AnswersEveryone {
    fn may_answer(&self, _host: &str, _device_id: &str) -> bool {
        true
    }

    fn attached_with_cards(&self, _device_id: &str, _host: &str, _tag: &str) -> bool {
        false
    }
}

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

struct Harness {
    relay: MockServer,
    engine: Arc<PushEngine>,
    _tmp: TempDir,
    tx: mpsc::UnboundedSender<ServerMsg>,
    rx: mpsc::UnboundedReceiver<ServerMsg>,
}

impl Harness {
    async fn new() -> Self {
        let relay = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/push"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"apns_status": 200})))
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
        cfg.hosts.insert("sat".into(), HostClass::Personal);
        let cfg = Arc::new(Mutex::new(cfg));
        let source: ConfigSource = Arc::new(move || cfg.lock().unwrap().clone());
        let engine = PushEngine::new(source, "tokyo".into(), None).expect("an engine");
        engine.set_approval_eligibility(Arc::new(AnswersEveryone));
        let (tx, rx) = mpsc::unbounded_channel();
        Harness {
            relay,
            engine,
            _tmp: tmp,
            tx,
            rx,
        }
    }

    fn register(&mut self, device: &str) {
        let handled = self.engine.dispatch(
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
            Some(device),
            &self.tx,
        );
        assert_eq!(handled, Dispatched::Handled);
        while self.rx.try_recv().is_ok() {}
    }

    /// Seed the host as empty and take the device's baseline at `t`.
    async fn start(&mut self, t: DateTime<Utc>) {
        self.engine.ingest(jobs(vec![]), t);
        self.engine.ingest(queue(vec![]), t);
        self.engine.step_at(t).await;
    }

    /// The `data.kind` of every request the relay received.
    async fn kinds_posted(&self) -> BTreeSet<String> {
        self.relay
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .map(|r| {
                let body: Value = serde_json::from_slice(&r.body).expect("a JSON body");
                body["data"]["kind"]
                    .as_str()
                    .expect("every request names a kind")
                    .to_string()
            })
            .collect()
    }
}

fn job(suffix: &str, paused_at: DateTime<Utc>) -> MotherJob {
    serde_json::from_value(json!({
        "id": format!("20261126T100000Z-{suffix}"), "state": "awaiting",
        "title": "t", "repo": "r", "plan_path": "/p.md",
        "paused_reason": "user", "paused_at": paused_at.to_rfc3339(),
    }))
    .unwrap()
}

fn jobs(jobs: Vec<MotherJob>) -> ServerMsg {
    ServerMsg::MotherJobs {
        jobs,
        host: Some("sat".into()),
    }
}

fn queue(queue: Vec<PrQueueItem>) -> ServerMsg {
    ServerMsg::PerriState {
        tag: "f-00000000".into(),
        queue,
        current: None,
        jira_site: None,
        host: Some("sat".into()),
        queue_unfetched: false,
    }
}

fn pr(number: u64) -> PrQueueItem {
    PrQueueItem {
        repo: "someone/some-repo".into(),
        number,
        title: "t".into(),
        author: "a".into(),
        bucket: "requested".into(),
        url: "https://github.com/someone/some-repo/pull/1".into(),
        tickets: vec![],
        changed_lines: Some(10),
        ..Default::default()
    }
}

fn decision() -> ServerMsg {
    ServerMsg::DecisionRequest {
        tag: "claudia-x".into(),
        request_id: "req-1".into(),
        prompt: "p".into(),
        detail: None,
        choices: (0..2)
            .map(|i| DecisionChoice {
                id: format!("c{i}"),
                label: "l".into(),
                detail: None,
                is_default: i == 0,
            })
            .collect(),
        context_pane_id: None,
        host: Some("sat".into()),
        deadline: None,
        agent_class: Some(AgentClass::Claudia),
        operator_presence: Some(Presence::Active),
        repo: None,
        repo_owner: None,
    }
}

fn approval() -> ServerMsg {
    ServerMsg::ApprovalPending {
        tag: "cody-1".into(),
        count: 1,
        host: Some("sat".into()),
        devices_may_answer: true,
        agent_class: Some(AgentClass::Other),
        repo: None,
        repo_owner: None,
    }
}

#[tokio::test]
async fn every_kind_word_an_engine_posts_is_in_the_relays_list() {
    let relay = relay_kinds();
    let mut h = Harness::new().await;
    let t0 = base();
    h.register("dev-1");
    h.start(t0).await;

    // The host has been heard from for 15 s, so nothing below counts as
    // "already waiting when the daemon started".
    let t1 = t0 + secs(15);
    h.engine.ingest(jobs(vec![job("3f9a1c2e", t1)]), t1);
    h.engine.ingest(queue(vec![pr(4821)]), t1);
    h.engine.ingest(decision(), t1);
    h.engine.ingest(approval(), t1);
    h.engine.step_at(t1).await;
    h.engine.step_at(t1 + secs(45)).await;
    h.engine.step_at(t1 + secs(150)).await;

    let posted = h.kinds_posted().await;
    for kind in ["mother", "review", "decision", "approval"] {
        assert!(
            posted.contains(kind),
            "the scenario should have posted a {kind} push; posted: {posted:?}"
        );
    }
    let missing: Vec<&String> = posted.difference(&relay).collect();
    assert!(
        missing.is_empty(),
        "the engine posted kind words the relay does not list: {missing:?}"
    );
}

#[tokio::test]
async fn the_summary_word_an_engine_posts_is_in_the_relays_list() {
    let relay = relay_kinds();
    let mut h = Harness::new().await;
    let t0 = base();
    h.register("dev-1");
    h.start(t0).await;

    // A burst of four jobs at once is delivered as one Summary.
    let t1 = t0 + secs(15);
    let burst: Vec<MotherJob> = ["aaaaaaa1", "aaaaaaa2", "aaaaaaa3", "aaaaaaa4"]
        .iter()
        .map(|s| job(s, t1))
        .collect();
    h.engine.ingest(jobs(burst), t1);
    h.engine.step_at(t1).await;
    h.engine.step_at(t1 + secs(150)).await;

    let posted = h.kinds_posted().await;
    assert!(
        posted.contains("summary"),
        "four jobs at once should be delivered as a Summary; posted: {posted:?}"
    );
    let missing: Vec<&String> = posted.difference(&relay).collect();
    assert!(missing.is_empty(), "{missing:?}");
}
