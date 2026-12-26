//! **Perri from devices** (`docs/perri-from-devices.md`), adversarially, from
//! outside the daemons: a real primary, a real **personal** satellite `kobe`
//! with Perri wired in as `nostromd` wires her (a real decision store and
//! posting engine, a real `PerriRunner` over a fake session host), the
//! satellite's operator app (the person who accepts devices), an accepted Act
//! iPhone, and a fake GitHub (`wiremock`) that records every request and fails
//! the test on any route the engine must never use (a merge least of all).
//!
//! Three things a device may do, each checked on the primary and again by the
//! satellite on its own record:
//!
//! * `device_act_perri_start` (kind `perri_start`, tag `perri`, body
//!   `"perri_start"`): start Perri's standard review;
//! * `device_act_perri_decide` (kind `perri_decide`, tag `perri`, body
//!   `"{decision_id}\n{card_digest}\n{review_digest}\n{answer}\n{nonce}"`):
//!   answer one of her open decisions with approve, request_changes or leave;
//! * `perri_review_read`: read one drafted review's text.
//!
//! Every refusal case asserts four things: nothing was posted to the fake
//! GitHub, no run was started, the decision record is as it was (unless the
//! case says otherwise), and the device was told the named closed code.
//!
//! The phone's side is written from the contract: the signed bytes are the Act
//! envelope of `tests/support/act_world.rs`; the card digest is the one the
//! card carries (the phone hashes what it rendered); the review digest is
//! computed here from the text the phone read (or the bare approval, or
//! `leave`). Freshness is judged by the Act clock both daemons move together
//! (`advance_act_clock`); a decision's `offered_at_ms` is the store's own wall
//! clock, which nothing here moves.
//!
//! Names are placeholders: `kobe`, `sendai`, `acme/web`, `Rivera iPhone`.

#![recursion_limit = "512"]
#![allow(
    dead_code,
    unused_imports,
    clippy::type_complexity,
    clippy::result_large_err,
    clippy::too_many_arguments,
    clippy::large_enum_variant
)]

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;
#[path = "support/perri_run_fakes.rs"]
mod fakes;
#[path = "support/watch_rig.rs"]
mod watch;

include!("support/act_world.rs");

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::AtomicBool;

use async_trait::async_trait;
use chrono::Utc;
use nostromo::data::perri_decisions::device::{
    card_digest as card_digest_of, PerriDecisionCard, PerriDeviceGate, PerriDeviceRun,
    ReviewWithheld, TextWithheld,
};
use nostromo::data::perri_decisions::digest::{leave_digest, review_digest};
use nostromo::data::perri_decisions::post::{mac, EngineConfig, TokenSource};
use nostromo::data::perri_decisions::store::NewDecision;
use nostromo::data::perri_decisions::{
    random_id, Answer, AnsweredByKind, AutoGate, AutoSkip, BatchLabel, Confidence,
    DecisionKind as PdKind, DecisionPr, DecisionState, DecisionStore, Engine as DecisionEngine,
    FindingCounts, InlineComment, NeverArmed, PerriDecision, PostedReview, Recommendation,
    ReviewDraft, ReviewEvent, Side,
};
use nostromo::data::perri_queue::{CiState, PrQueueItem, PrQueueSnapshot};
use nostromo::ipc::act::ActivityKind;
use nostromo::perri_run::{
    DenyCounter, PerriRunConfig, PerriRunHost, PerriRunner, Preflight, RunFailure, RunState,
    RunnerDeps, StartOutcome, StartedBy,
};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// The personal satellite under test.
const SAT: &str = "kobe";
/// A host a signature may name instead.
const ELSEWHERE: &str = "sendai";
/// Both Perri verbs are signed for this tag.
const PERRI: &str = "perri";
const REPO: &str = "acme/web";
/// On the built-in protected list (`DEFAULT_PHI_REPOS`).
const PHI_REPO: &str = "acme/admin-portal";
const IPAD: &str = "Rivera iPad";
const MAC_NAME: &str = "desk-mac";
const CRED: &str = "fake-perri-devices-credential";
/// The token's own login on the fake.
const ME: &str = "operator-login";

// ═════════════════════════════════════════════════════════════════════════════
// the fake GitHub
// ═════════════════════════════════════════════════════════════════════════════

#[derive(Clone, Debug)]
enum PostReply {
    Created,
    Status(u16),
}

#[derive(Clone, Debug)]
struct FakePr {
    head: String,
    reviews: Vec<Value>,
}

#[derive(Clone, Debug)]
struct Rec {
    method: String,
    path: String,
    body: Vec<u8>,
}

impl Rec {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("a JSON body")
    }
}

#[derive(Default)]
struct GhState {
    prs: HashMap<(String, u64), FakePr>,
    post_replies: VecDeque<PostReply>,
    requests: Vec<Rec>,
    unexpected: Vec<String>,
    next_id: u64,
    /// `GET /user` answers 503 (GitHub is down).
    user_down: bool,
}

struct Responder(Arc<Mutex<GhState>>);

impl Respond for Responder {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let mut st = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let path = req.url.path().to_string();
        let method = req.method.as_str().to_string();
        st.requests.push(Rec {
            method: method.clone(),
            path: path.clone(),
            body: req.body.clone(),
        });
        let ok = |v: Value| ResponseTemplate::new(200).set_body_json(v);
        let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        let key = |o: &str, n: &str, num: &str| -> Option<(String, u64)> {
            Some((format!("{o}/{n}"), num.parse().ok()?))
        };
        let unexpected = |st: &mut GhState| {
            st.unexpected.push(format!("{method} {path}"));
            ResponseTemplate::new(418)
        };
        match (req.method.as_str(), segs.as_slice()) {
            ("GET", ["user"]) if st.user_down => ResponseTemplate::new(503),
            ("GET", ["user"]) => ok(json!({"login": ME, "id": 1})),
            ("GET", ["repos", o, n, "pulls", num]) => match key(o, n, num) {
                Some(k) => match st.prs.get(&k) {
                    Some(p) => ok(json!({
                        "number": k.1, "state": "open", "merged": false,
                        "title": "t", "body": "b",
                        "head": {"sha": p.head, "ref": "feature"}, "base": {"ref": "main"},
                        "user": {"login": "alice"},
                    })),
                    None => ResponseTemplate::new(404),
                },
                None => unexpected(&mut st),
            },
            ("GET", ["repos", o, n, "pulls", num, "reviews"]) => match key(o, n, num) {
                Some(k) => match st.prs.get(&k) {
                    Some(p) => {
                        let page = req
                            .url
                            .query_pairs()
                            .find(|(k, _)| k == "page")
                            .and_then(|(_, v)| v.parse::<usize>().ok())
                            .unwrap_or(1);
                        if page > 1 {
                            ok(json!([]))
                        } else {
                            ok(Value::Array(p.reviews.clone()))
                        }
                    }
                    None => ResponseTemplate::new(404),
                },
                None => unexpected(&mut st),
            },
            ("POST", ["repos", o, n, "pulls", num, "reviews"]) => {
                let Some(k) = key(o, n, num) else {
                    return unexpected(&mut st);
                };
                if !st.prs.contains_key(&k) {
                    return ResponseTemplate::new(404);
                }
                let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
                match st.post_replies.pop_front().unwrap_or(PostReply::Created) {
                    PostReply::Created => {
                        st.next_id += 1;
                        let id = 9000 + st.next_id;
                        let state = match body["event"].as_str() {
                            Some("REQUEST_CHANGES") => "CHANGES_REQUESTED",
                            _ => "APPROVED",
                        };
                        st.prs.get_mut(&k).unwrap().reviews.push(json!({
                            "id": id, "user": {"login": ME}, "commit_id": body["commit_id"],
                            "submitted_at": Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
                            "state": state, "body": body["body"],
                        }));
                        ok(json!({"id": id, "state": state}))
                    }
                    PostReply::Status(code) => {
                        ResponseTemplate::new(code).set_body_json(json!({"message": "x"}))
                    }
                }
            }
            ("GET", ["repos", _, _, "commits", _, "check-runs"]) => ok(json!({
                "total_count": 1,
                "check_runs": [{"name": "ci", "status": "completed", "conclusion": "success"}],
            })),
            ("GET", ["repos", _, _, "commits", sha, "status"]) => ok(json!({
                "state": "success", "sha": sha,
                "statuses": [{"context": "ci/legacy", "state": "success"}],
            })),
            _ => unexpected(&mut st),
        }
    }
}

struct Gh {
    _server: MockServer,
    uri: String,
    state: Arc<Mutex<GhState>>,
}

impl Gh {
    async fn start() -> Gh {
        let server = MockServer::start().await;
        let state = Arc::new(Mutex::new(GhState::default()));
        Mock::given(any())
            .respond_with(Responder(Arc::clone(&state)))
            .mount(&server)
            .await;
        Gh {
            uri: server.uri(),
            _server: server,
            state,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, GhState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn add_pr(&self, repo: &str, number: u64, head: &str) {
        self.lock().prs.insert(
            (repo.to_string(), number),
            FakePr {
                head: head.to_string(),
                reviews: vec![],
            },
        );
    }

    fn script_posts(&self, replies: Vec<PostReply>) {
        self.lock().post_replies.extend(replies);
    }

    fn set_user_down(&self, down: bool) {
        self.lock().user_down = down;
    }

    fn posts(&self) -> Vec<Rec> {
        self.lock()
            .requests
            .iter()
            .filter(|r| r.method == "POST")
            .cloned()
            .collect()
    }

    /// Only the routes the engine may use, only GET and POST, no merge, no
    /// GraphQL, and the only write a review POST.
    fn verify(&self) {
        let st = self.lock();
        assert!(
            st.unexpected.is_empty(),
            "requests to routes the engine must never use: {:?}",
            st.unexpected
        );
        for r in &st.requests {
            assert!(r.method == "GET" || r.method == "POST", "{r:?}");
            assert!(
                !r.path.contains("/merge") && !r.path.contains("graphql"),
                "no merge, no GraphQL: {} {}",
                r.method,
                r.path
            );
            if r.method == "POST" {
                let segs: Vec<&str> = r.path.trim_start_matches('/').split('/').collect();
                assert!(
                    matches!(segs.as_slice(), ["repos", _, _, "pulls", _, "reviews"]),
                    "the only write is a review POST: {}",
                    r.path
                );
            }
        }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// Perri on the satellite
// ═════════════════════════════════════════════════════════════════════════════

/// The preflight's facts: Perri on or off here, GitHub as the fake answers
/// `GET /user` (with the runner's own 3 s limit).
struct GhPreflight {
    uri: String,
    enabled: AtomicBool,
}

#[async_trait]
impl Preflight for GhPreflight {
    fn perri_enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    fn posture_critical(&self) -> bool {
        false
    }

    async fn github_reachable(&self) -> bool {
        let Ok(http) = reqwest::Client::builder()
            .timeout(Duration::from_secs(3))
            .build()
        else {
            return false;
        };
        http.get(format!("{}/user", self.uri))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
    }
}

struct Armed;

impl AutoGate for Armed {
    fn still_armed(&self, _grant_id: &str) -> bool {
        true
    }
}

/// How a world is built.
#[derive(Clone)]
struct Cfg {
    egress: Egress,
    /// The "Perri from devices" switch at start.
    switch_on: bool,
    /// `[agents.perri]` on this Mac.
    perri_enabled: bool,
    /// `phi_repos_exempt` (the built-in list minus these is protected).
    phi_exempt: Vec<String>,
    /// Auto mode's gate armed (job 7a's), for an auto-posted decision.
    auto_armed: bool,
}

impl Default for Cfg {
    fn default() -> Self {
        Cfg {
            egress: Egress::Personal,
            switch_on: true,
            perri_enabled: true,
            phi_exempt: vec![],
            auto_armed: false,
        }
    }
}

struct PerriSide {
    runner: Arc<PerriRunner>,
    host: Arc<fakes::FakeHost>,
    preflight: Arc<GhPreflight>,
    engine: Arc<DecisionEngine>,
    queue: tokio::sync::watch::Sender<Option<PrQueueSnapshot>>,
    phi_repos: Vec<String>,
    dir: TempDir,
}

fn perri_side(gh: &Gh, cfg: &Cfg) -> PerriSide {
    let dir = TempDir::new().unwrap();
    for d in ["state", "scratch", "projects"] {
        std::fs::create_dir_all(dir.path().join(d)).unwrap();
    }
    let phi_repos = nostromo::config::resolve_phi_repos(&[], &cfg.phi_exempt)
        .expect("a PHI list")
        .repos;
    let store = Arc::new(DecisionStore::open(&dir.path().join("state"), SAT));
    let token: TokenSource = Arc::new(|| Some(CRED.to_string()));
    let mut ec = EngineConfig::new(gh.uri.clone(), token, None);
    ec.reconcile_retry = Duration::from_millis(50);
    ec.reconcile_attempts = 3;
    ec.phi_repos = phi_repos.clone();
    if cfg.auto_armed {
        ec.gate = Arc::new(Armed);
    }
    let engine = DecisionEngine::new(store, ec);
    let (queue, queue_rx) = tokio::sync::watch::channel(Some(fakes::queue_1_to(3)));
    let host = fakes::FakeHost::new(Some(dir.path().join("projects")));
    let preflight = Arc::new(GhPreflight {
        uri: gh.uri.clone(),
        enabled: AtomicBool::new(cfg.perri_enabled),
    });
    let runner = PerriRunner::open(RunnerDeps {
        host: Arc::clone(&host) as Arc<dyn PerriRunHost>,
        preflight: Arc::clone(&preflight) as Arc<dyn Preflight>,
        engine: Arc::clone(&engine),
        queue: queue_rx,
        state_root: dir.path().join("state"),
        scratch_root: Some(dir.path().join("scratch")),
        projects_dir: Some(dir.path().join("projects")),
        config: PerriRunConfig::default(),
        denials: Arc::new(DenyCounter::default()),
    });
    PerriSide {
        runner,
        host,
        preflight,
        engine,
        queue,
        phi_repos,
        dir,
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// decisions, recorded as `perri.propose_decision` records them
// ═════════════════════════════════════════════════════════════════════════════

fn head(c: char) -> String {
    c.to_string().repeat(40)
}

fn approve_draft() -> ReviewDraft {
    ReviewDraft {
        event: ReviewEvent::Approve,
        body: "Looks good. Two nits.".into(),
        comments: vec![InlineComment {
            path: "src/lib.rs".into(),
            line: 12,
            side: Side::Right,
            body: "Prefer `?` here.".into(),
        }],
    }
}

fn rc_draft() -> ReviewDraft {
    ReviewDraft {
        event: ReviewEvent::RequestChanges,
        body: "Please add a test for the empty list.".into(),
        comments: vec![InlineComment {
            path: "src/queue.rs".into(),
            line: 40,
            side: Side::Right,
            body: "This unwraps None.".into(),
        }],
    }
}

fn single(rec: Recommendation, draft: Option<ReviewDraft>, repo: &str, n: u64) -> NewDecision {
    NewDecision {
        run_id: None,
        kind: PdKind::Single,
        prs: vec![DecisionPr {
            repo: repo.into(),
            number: n,
            head_sha: head('a'),
            title: format!("Fix the thing #{n}"),
            author: "alice".into(),
            changed_lines: Some(12),
            ci: CiState::Success,
            protected: false,
        }],
        recommendation: rec,
        confidence: Confidence::High,
        checks_incomplete: false,
        denied_commands: 0,
        draft_secret: false,
        counts: FindingCounts::default(),
        reasoning: "Small change with tests.".into(),
        reasoning_redacted: false,
        draft,
        batch_label: None,
    }
}

fn approve_on(n: u64) -> NewDecision {
    single(Recommendation::Approve, Some(approve_draft()), REPO, n)
}

fn batch_of(members: &[u64]) -> NewDecision {
    NewDecision {
        run_id: None,
        kind: PdKind::Batch,
        prs: members
            .iter()
            .map(|n| DecisionPr {
                repo: REPO.into(),
                number: *n,
                head_sha: head('b'),
                title: format!("Bump dep #{n}"),
                author: "dependabot".into(),
                changed_lines: Some(2),
                ci: CiState::Success,
                protected: false,
            })
            .collect(),
        recommendation: Recommendation::Approve,
        confidence: Confidence::High,
        checks_incomplete: false,
        denied_commands: 0,
        draft_secret: false,
        counts: FindingCounts::default(),
        reasoning: "Patch bumps, CI green.".into(),
        reasoning_redacted: false,
        draft: None,
        batch_label: Some(BatchLabel::DependencyBumps),
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// the phone's side: what it signs, what it computes
// ═════════════════════════════════════════════════════════════════════════════

/// The five fields a decide signs.
#[derive(Clone, Debug)]
struct Fields {
    id: String,
    card_digest: String,
    review_digest: String,
    nonce: String,
    answer: Answer,
}

impl Fields {
    fn of(card: &PerriDecisionCard, answer: Answer, review_digest: &str) -> Fields {
        Fields {
            id: card.id.clone(),
            card_digest: card.card_digest.clone(),
            review_digest: review_digest.to_string(),
            nonce: card.nonce.clone(),
            answer,
        }
    }

    fn body(&self) -> String {
        format!(
            "{}\n{}\n{}\n{}\n{}",
            self.id,
            self.card_digest,
            self.review_digest,
            self.answer.as_str(),
            self.nonce
        )
    }
}

fn decide_msg(signer: &Signer<'_>, host: &str, f: &Fields, at_ms: u64) -> ClientMsg {
    decide_msg_to(signer, host, host, f, at_ms)
}

/// A decide sent to `to`, signed for `signed_for`.
fn decide_msg_to(
    signer: &Signer<'_>,
    to: &str,
    signed_for: &str,
    f: &Fields,
    at_ms: u64,
) -> ClientMsg {
    let id = fresh_action_id();
    ClientMsg::DeviceActPerriDecide {
        host: to.into(),
        decision_id: f.id.clone(),
        card_digest: f.card_digest.clone(),
        review_digest: f.review_digest.clone(),
        nonce: f.nonce.clone(),
        answer: f.answer,
        proof: signer.proof(
            "perri_decide",
            signed_for,
            PERRI,
            f.body().as_bytes(),
            &id,
            at_ms,
        ),
    }
}

fn start_msg(signer: &Signer<'_>, host: &str, at_ms: u64) -> ClientMsg {
    let id = fresh_action_id();
    ClientMsg::DeviceActPerriStart {
        host: host.into(),
        proof: signer.proof("perri_start", host, PERRI, b"perri_start", &id, at_ms),
    }
}

fn aid(msg: &ClientMsg) -> String {
    match msg {
        ClientMsg::DeviceActPerriStart { proof, .. }
        | ClientMsg::DeviceActPerriDecide { proof, .. } => proof.action_id.clone(),
        other => panic!("not a Perri verb: {other:?}"),
    }
}

fn posted_of(d: &ReviewDraft) -> PostedReview {
    PostedReview {
        event: d.event,
        body: d.body.clone(),
        comments: d.comments.clone(),
    }
}

/// The review digest of the draft as the phone read it.
fn digest_of(d: &ReviewDraft) -> String {
    review_digest(&posted_of(d))
}

fn bare_digest() -> String {
    review_digest(&PostedReview::bare_approval())
}

/// A well-formed id, nonce or digest that names nothing.
fn made_up(len: usize) -> String {
    "Q".repeat(len)
}

// ═════════════════════════════════════════════════════════════════════════════
// what the phone is told
// ═════════════════════════════════════════════════════════════════════════════

/// `(state, reason, by, choice, run_id)` of one `device_act_result`.
type Told = (
    ActState,
    Option<ActRefusal>,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn told_of(m: &ServerMsg, id: &str) -> Option<Told> {
    match m {
        ServerMsg::DeviceActResult {
            action_id,
            state,
            reason,
            by,
            choice,
            run_id,
            ..
        } if action_id == id => Some((*state, *reason, by.clone(), choice.clone(), run_id.clone())),
        _ => None,
    }
}

/// Written out here: the states after which nothing more is said of an id.
fn last_word(s: ActState) -> bool {
    matches!(
        s,
        ActState::Refused
            | ActState::Answered
            | ActState::AnsweredElsewhere
            | ActState::Lost
            | ActState::RunStarted
            | ActState::RunInProgress
            | ActState::Delivered
            | ActState::Stopped
            | ActState::NotRunning
            | ActState::TakenBack
    )
}

async fn tell(conn: &mut Conn, id: &str) -> Vec<Told> {
    let mut out: Vec<Told> = Vec::new();
    loop {
        let what = format!("a result for {id} (so far {out:?})");
        let m = conn
            .next_matching(&what, |m| told_of(m, id).is_some())
            .await;
        let t = told_of(&m, id).unwrap();
        out.push(t.clone());
        if last_word(t.0) {
            return out;
        }
    }
}

fn no(reason: ActRefusal) -> Vec<Told> {
    vec![(ActState::Refused, Some(reason), None, None, None)]
}

/// Refused by the satellite: after its durable `received` record.
fn no_after_received(reason: ActRefusal) -> Vec<Told> {
    vec![
        (ActState::Received, None, None, None, None),
        (ActState::Refused, Some(reason), None, None, None),
    ]
}

fn yes(by: &str, answer: Answer) -> Vec<Told> {
    vec![
        (ActState::Received, None, None, None, None),
        (
            ActState::Answered,
            None,
            Some(by.to_string()),
            Some(answer.as_str().to_string()),
            None,
        ),
    ]
}

/// The last word only.
fn last(story: &[Told]) -> Told {
    story.last().cloned().expect("a result")
}

/// The satellite's projection as a phone is sent it.
#[derive(Debug, Clone)]
struct Proj {
    gate: PerriDeviceGate,
    queue_count: u32,
    run: Option<PerriDeviceRun>,
    cards: Vec<PerriDecisionCard>,
}

fn proj_of(m: &ServerMsg, host: &str) -> Option<Proj> {
    match m {
        ServerMsg::PerriDeviceState {
            host: Some(h),
            gate,
            queue_count,
            run,
            decisions,
            ..
        } if h == host => Some(Proj {
            gate: *gate,
            queue_count: *queue_count,
            run: run.clone(),
            cards: decisions.clone(),
        }),
        _ => None,
    }
}

/// The review text frame for `id`: `(review, withheld)`.
fn text_of(m: &ServerMsg, id: &str) -> Option<(Option<ReviewDraft>, Option<ReviewWithheld>)> {
    match m {
        ServerMsg::PerriReviewText {
            decision_id,
            review,
            withheld,
            ..
        } if decision_id == id => Some((review.clone(), *withheld)),
        _ => None,
    }
}

/// The first projection from `SAT` that satisfies `pred`, waiting for one.
/// Like the phone's screen it is not used up: it stays unread (a later card
/// read finds it again), and every projection older than it is dropped, so a
/// wait for a new gate never matches one the phone had before.
async fn projection(conn: &mut Conn, what: &str, pred: impl Fn(&Proj) -> bool) -> Proj {
    let is = |m: &ServerMsg| proj_of(m, SAT).is_some_and(|p| pred(&p));
    let m = match conn.inbox.iter().position(is) {
        Some(at) => {
            let m = conn.inbox[at].clone();
            let mut i = 0;
            conn.inbox.retain(|o| {
                let keep = i >= at || proj_of(o, SAT).is_none();
                i += 1;
                keep
            });
            m
        }
        None => {
            // The match is the newest frame read: whatever is left is older.
            let m = conn.next_matching(what, is).await;
            conn.inbox.retain(|o| proj_of(o, SAT).is_none());
            conn.inbox.push(m.clone());
            m
        }
    };
    proj_of(&m, SAT).unwrap()
}

async fn read_review(conn: &mut Conn, id: &str) -> (Option<ReviewDraft>, Option<ReviewWithheld>) {
    conn.send(&ClientMsg::PerriReviewRead {
        host: SAT.into(),
        decision_id: id.into(),
    })
    .await;
    let m = conn
        .next_matching("the review text", |m| text_of(m, id).is_some())
        .await;
    text_of(&m, id).unwrap()
}

// ═════════════════════════════════════════════════════════════════════════════
// the world
// ═════════════════════════════════════════════════════════════════════════════

/// Another device of the operator's, with its own key.
struct Dev {
    phone: Phone,
    key: DeviceKey,
}

impl Dev {
    fn signer(&self) -> Signer<'_> {
        Signer::new(&self.key, &self.phone.id)
    }
}

struct PW {
    phone: Phone,
    key: DeviceKey,
    app: App,
    admin: Conn,
    sat: Sat,
    primary: Rig,
    gh: Gh,
    p: PerriSide,
    ahead: Duration,
}

impl PW {
    async fn new() -> PW {
        Self::with(Cfg::default()).await
    }

    async fn with(cfg: Cfg) -> PW {
        let gh = Gh::start().await;
        let p = perri_side(&gh, &cfg);
        let primary = Rig::new().await;
        let mut admin = primary.unix(vec![Topic::Devices], false).await;
        let opts = Opts {
            perri_run: Some(Arc::clone(&p.runner)),
            phi_repos: Some(p.phi_repos.clone()),
            ..Opts::default()
        };
        let sat = join_with(&primary, SAT, cfg.egress, true, &opts).await;
        sat.server.device_perri().configure(cfg.switch_on, None);
        let mut app = App::connect(&sat.socket).await;
        let mut phone = Phone::new(&primary, PHONE).await;
        let key = DeviceKey::new();
        grant_act(&mut admin, &mut phone, &key).await;
        if cfg.egress == Egress::Personal {
            app.accept_and_check(&phone.id, &key, true).await;
            phone
                .state("the host accepting", |s| s.hosts == [SAT])
                .await;
        }
        PW {
            phone,
            key,
            app,
            admin,
            sat,
            primary,
            gh,
            p,
            ahead: Duration::ZERO,
        }
    }

    fn now_ms(&self) -> u64 {
        real_now_ms() + self.ahead.as_millis() as u64
    }

    /// Move both daemons' Act clocks forward.
    fn advance(&mut self, by: Duration) {
        self.primary.server.advance_act_clock(by);
        self.sat.server.advance_act_clock(by);
        self.ahead += by;
    }

    fn signer(&self) -> Signer<'_> {
        Signer::new(&self.key, &self.phone.id)
    }

    fn store(&self) -> &Arc<DecisionStore> {
        self.p.engine.store()
    }

    /// Record a decision (and put its PRs on the fake GitHub).
    fn propose(&self, mut n: NewDecision) -> PerriDecision {
        for pr in &mut n.prs {
            // As `perri.propose_decision` judges it: this Mac's rule.
            pr.protected = self.p.engine.is_protected(&pr.repo);
            self.gh.add_pr(&pr.repo, pr.number, &pr.head_sha);
        }
        self.store().propose(n).expect("proposed")
    }

    fn record(&self, id: &str) -> PerriDecision {
        self.store().get(id).expect("the decision")
    }

    fn records(&self) -> Vec<PerriDecision> {
        self.store().list()
    }

    /// The card of `id` as the satellite would send it now (same nonce, same
    /// state), from the phone's own projection.
    async fn card_now(&mut self, id: &str) -> PerriDecisionCard {
        let rec = self.record(id);
        card_on(&mut self.phone.conn, &rec).await
    }

    fn decide(&self, f: &Fields) -> ClientMsg {
        decide_msg(&self.signer(), SAT, f, self.now_ms())
    }

    fn start(&self) -> ClientMsg {
        start_msg(&self.signer(), SAT, self.now_ms())
    }

    async fn run(&mut self, msg: &ClientMsg) -> Vec<Told> {
        let id = aid(msg);
        self.phone.conn.send(msg).await;
        tell(&mut self.phone.conn, &id).await
    }

    async fn settle(&self) {
        tokio::time::timeout(Duration::from_secs(30), self.p.engine.idle())
            .await
            .expect("the engine went idle");
    }

    /// A second Act device of `kind`, accepted on the satellite.
    async fn add_device(&mut self, name: &str, kind: DeviceKind, accept: bool) -> Dev {
        let mut phone = connect_kind(&self.primary, name, kind).await;
        let key = DeviceKey::new();
        grant_act(&mut self.admin, &mut phone, &key).await;
        if accept {
            self.app.accept_and_check(&phone.id, &key, true).await;
            phone
                .state("the host accepting", |s| s.hosts == [SAT])
                .await;
        }
        Dev { phone, key }
    }

    /// Nothing posted, no run, the records as they were.
    fn assert_untouched(&self, before: &[PerriDecision], what: &str) {
        assert!(
            self.gh.posts().is_empty(),
            "{what}: something was posted: {:?}",
            self.gh.posts()
        );
        self.assert_no_run(what);
        assert_eq!(self.records(), before, "{what}: the records changed");
        self.gh.verify();
    }

    fn assert_no_run(&self, what: &str) {
        assert!(
            self.p.runner.current().is_none(),
            "{what}: a run was started: {:?}",
            self.p.runner.current()
        );
        assert!(
            self.p.host.spawns().is_empty(),
            "{what}: a session was spawned"
        );
    }

    /// Lines on the satellite's Device activity log.
    fn sat_lines(&self) -> Vec<ActivityEntry> {
        entries_of(&sat_log(&self.sat))
    }
}

async fn card_on(conn: &mut Conn, rec: &PerriDecision) -> PerriDecisionCard {
    let p = projection(conn, &format!("the card of {} as it is now", rec.id), |p| {
        p.cards
            .iter()
            .any(|c| c.id == rec.id && c.nonce == rec.nonce && c.state == rec.state)
    })
    .await;
    p.cards.into_iter().find(|c| c.id == rec.id).unwrap()
}

/// A device of `kind`, minted and connected, on Watch (no Act).
async fn connect_kind(primary: &Rig, name: &str, kind: DeviceKind) -> Phone {
    let r = primary
        .registry
        .redeem(name, kind, None, None)
        .expect("a device record");
    let mut conn = primary.device(&r.token, &[], vec![]).await;
    conn.next_matching("the first Act state", |m| as_state(m).is_some())
        .await;
    Phone {
        id: r.device_id,
        name: r.name,
        token: r.token,
        conn,
    }
}

/// No `perri_review_text` with a review anywhere in what `conn` was sent.
async fn assert_no_text_delivered(conn: &mut Conn, what: &str) {
    conn.sync().await;
    for m in &conn.inbox {
        if let ServerMsg::PerriReviewText { review, .. } = m {
            assert!(review.is_none(), "{what}: a review's text was delivered");
        }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// 1. the signature
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forged_signature_another_keys_signature_and_one_signed_for_another_host_are_each_bad_proof(
) {
    let mut w = PW::new().await;
    let d = w.propose(approve_on(1));
    let card = w.card_now(&d.id).await;
    let f = Fields::of(&card, Answer::Approve, &digest_of(&approve_draft()));
    let before = w.records();

    // Forged: the right fields, a signature by nobody.
    let mut forged = w.decide(&f);
    if let ClientMsg::DeviceActPerriDecide { proof, .. } = &mut forged {
        proof.sig = URL_SAFE_NO_PAD.encode([7u8; 70]);
    }
    assert_eq!(w.run(&forged).await, no(ActRefusal::BadProof), "forged");

    // A valid signature, by a key that is not this device's.
    let other = DeviceKey::new();
    let by_other = decide_msg(&Signer::new(&other, &w.phone.id), SAT, &f, w.now_ms());
    assert_eq!(
        w.run(&by_other).await,
        no(ActRefusal::BadProof),
        "another key"
    );
    let start_by_other = start_msg(&Signer::new(&other, &w.phone.id), SAT, w.now_ms());
    assert_eq!(
        w.run(&start_by_other).await,
        no(ActRefusal::BadProof),
        "a start by another key"
    );

    // Signed for sendai, sent to kobe.
    let misaddressed = decide_msg_to(&w.signer(), SAT, ELSEWHERE, &f, w.now_ms());
    assert_eq!(
        w.run(&misaddressed).await,
        no(ActRefusal::BadProof),
        "signed for another host"
    );
    let id = fresh_action_id();
    let start_elsewhere = ClientMsg::DeviceActPerriStart {
        host: SAT.into(),
        proof: w.signer().proof(
            "perri_start",
            ELSEWHERE,
            PERRI,
            b"perri_start",
            &id,
            w.now_ms(),
        ),
    };
    assert_eq!(
        w.run(&start_elsewhere).await,
        no(ActRefusal::BadProof),
        "a start signed for another host"
    );

    // Signed as the other verb: a start's signature on a decide's frame.
    let id = fresh_action_id();
    let cross = ClientMsg::DeviceActPerriDecide {
        host: SAT.into(),
        decision_id: f.id.clone(),
        card_digest: f.card_digest.clone(),
        review_digest: f.review_digest.clone(),
        nonce: f.nonce.clone(),
        answer: f.answer,
        proof: w
            .signer()
            .proof("perri_start", SAT, PERRI, b"perri_start", &id, w.now_ms()),
    };
    assert_eq!(w.run(&cross).await, no(ActRefusal::BadProof), "cross-verb");

    w.assert_untouched(&before, "bad proofs");
    assert!(
        received_lines(&sat_log(&w.sat)).is_empty(),
        "the satellite recorded nothing as received"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// 2. freshness
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_decide_61_s_old_is_expired_11_s_ahead_is_clock_skew_59_s_old_is_taken_and_a_start_121_s_old_is_expired(
) {
    let mut w = PW::new().await;
    let d = w.propose(approve_on(1));
    let card = w.card_now(&d.id).await;
    let f = Fields::of(&card, Answer::Approve, &digest_of(&approve_draft()));
    // A minute on the Act clocks: a signature 59 s old is still after the
    // decision was offered.
    w.advance(Duration::from_secs(60));
    let before = w.records();

    let old = decide_msg(&w.signer(), SAT, &f, w.now_ms() - 61_000);
    assert_eq!(w.run(&old).await, no(ActRefusal::Expired), "61 s old");

    let ahead = decide_msg(&w.signer(), SAT, &f, w.now_ms() + 11_000);
    assert_eq!(w.run(&ahead).await, no(ActRefusal::ClockSkew), "11 s ahead");

    let old_start = start_msg(&w.signer(), SAT, w.now_ms() - 121_000);
    assert_eq!(
        w.run(&old_start).await,
        no(ActRefusal::Expired),
        "a start 121 s old"
    );
    w.assert_untouched(&before, "stale signatures");

    // A start is good for 120 s, a decide for 60.
    let start_100 = start_msg(&w.signer(), SAT, w.now_ms() - 100_000);
    let told = w.run(&start_100).await;
    assert_eq!(last(&told).0, ActState::RunStarted, "{told:?}");

    let ok = decide_msg(&w.signer(), SAT, &f, w.now_ms() - 59_000);
    assert_eq!(
        w.run(&ok).await,
        yes(PHONE, Answer::Approve),
        "59 s old is taken"
    );
    w.settle().await;
    assert_eq!(w.gh.posts().len(), 1, "posted once");
    w.gh.verify();
}

// ═════════════════════════════════════════════════════════════════════════════
// 3. signed before the offer
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_signed_before_a_re_offer_is_clock_skew_or_decision_changed_and_never_posts() {
    let mut w = PW::new().await;
    let d = w.propose(approve_on(1));
    let card = w.card_now(&d.id).await;
    let f = Fields::of(&card, Answer::Approve, &digest_of(&approve_draft()));
    // The phone signs, and the frame is held up.
    let held = w.decide(&f);

    // Meanwhile the Mac answers, GitHub fails it transiently, and the decision
    // is offered again under a new nonce, stamped later.
    w.gh.script_posts(vec![PostReply::Status(502)]);
    assert_eq!(
        w.p.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME)),
        nostromo::data::perri_decisions::AnswerResult::Accepted
    );
    w.settle().await;
    let reoffered = w.record(&d.id);
    assert_eq!(reoffered.state, DecisionState::Open);
    assert_ne!(reoffered.nonce, d.nonce, "a re-offer has a new nonce");
    assert!(reoffered.offered_at_ms > d.offered_at_ms);
    assert_eq!(w.gh.posts().len(), 1, "the Mac's one attempt");
    let before = w.records();

    // The held frame arrives.
    let story = w.run(&held).await;
    let (state, reason, ..) = last(&story);
    assert_eq!(state, ActState::Refused, "{story:?}");
    assert!(
        matches!(
            reason,
            Some(ActRefusal::ClockSkew | ActRefusal::DecisionChanged)
        ),
        "{story:?}"
    );

    // A phone whose clock is behind signs the new offer's own fields 20 s
    // before the Mac offered it: clock_skew, never a post.
    let card2 = w.card_now(&d.id).await;
    let f2 = Fields::of(&card2, Answer::Approve, &digest_of(&approve_draft()));
    let early = decide_msg(
        &w.signer(),
        SAT,
        &f2,
        reoffered.offered_at_ms as u64 - 20_000,
    );
    assert_eq!(
        w.run(&early).await,
        no_after_received(ActRefusal::ClockSkew),
        "signed before the offer"
    );
    assert_eq!(w.gh.posts().len(), 1, "no second post");
    assert_eq!(w.records(), before, "the record is as it was");

    // The same fields signed now are taken.
    let now = w.decide(&f2);
    assert_eq!(w.run(&now).await, yes(PHONE, Answer::Approve));
    w.settle().await;
    assert_eq!(w.gh.posts().len(), 2);
    w.gh.verify();
}

// ═════════════════════════════════════════════════════════════════════════════
// 4. the three bindings, one at a time
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_nonce_the_card_digest_or_the_review_digest_alone_wrong_is_decision_changed() {
    let mut w = PW::new().await;
    let d = w.propose(approve_on(1));
    let card = w.card_now(&d.id).await;
    let (text, withheld) = read_review(&mut w.phone.conn, &d.id).await;
    assert_eq!(withheld, None);
    let draft = text.expect("the draft");
    assert_eq!(draft, approve_draft(), "the draft, byte for byte");
    let good = Fields::of(&card, Answer::Approve, &digest_of(&draft));
    let before = w.records();

    // The nonce alone.
    let mut f = good.clone();
    f.nonce = random_id();
    assert_eq!(
        w.run(&w.decide(&f)).await,
        no_after_received(ActRefusal::DecisionChanged),
        "nonce"
    );

    // The card digest alone: the phone rendered a title the record does not
    // hold (the queue retitled the PR after it signed).
    let mut rendered = card.clone();
    rendered.prs[0].title = format!("{} (retitled)", rendered.prs[0].title);
    let mut f = good.clone();
    f.card_digest = card_digest_of(&rendered);
    assert_ne!(f.card_digest, good.card_digest);
    assert_eq!(
        w.run(&w.decide(&f)).await,
        no_after_received(ActRefusal::DecisionChanged),
        "card digest"
    );

    // The review digest alone: one character of the draft is not the one held.
    let mut changed = draft.clone();
    changed.body.replace_range(0..1, "l");
    let mut f = good.clone();
    f.review_digest = digest_of(&changed);
    assert_eq!(
        w.run(&w.decide(&f)).await,
        no_after_received(ActRefusal::DecisionChanged),
        "review digest"
    );
    w.assert_untouched(&before, "changed bindings");

    // All three right: taken.
    assert_eq!(w.run(&w.decide(&good)).await, yes(PHONE, Answer::Approve));
}

// ═════════════════════════════════════════════════════════════════════════════
// 5. who may act
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn view_and_pending_devices_are_refused_not_act_for_both_verbs_and_read_nothing_but_see_the_projection(
) {
    let mut w = PW::new().await;
    let d = w.propose(approve_on(1));
    let card = w.card_now(&d.id).await;
    let f = Fields::of(&card, Answer::Approve, &digest_of(&approve_draft()));
    let before = w.records();

    let mut view = connect_kind(&w.primary, "Viewing iPhone", DeviceKind::Iphone).await;
    let mut pending = connect_kind(&w.primary, "Pending iPhone", DeviceKind::Iphone).await;
    raise_for(&mut w.admin, &mut pending).await;
    pending
        .state("pending", |s| s.tier == ActTier::Pending)
        .await;

    for (what, dev) in [("view", &mut view), ("pending", &mut pending)] {
        let key = DeviceKey::new();
        let signer = Signer::new(&key, &dev.id);
        // They are still sent the projection.
        let p = projection(&mut dev.conn, &format!("{what}: the projection"), |p| {
            p.cards.iter().any(|c| c.id == d.id)
        })
        .await;
        assert_eq!(p.gate, PerriDeviceGate::Open, "{what}");

        let start = start_msg(&signer, SAT, w.now_ms());
        dev.conn.send(&start).await;
        assert_eq!(
            tell(&mut dev.conn, &aid(&start)).await,
            no(ActRefusal::NotAct),
            "{what}: start"
        );
        let decide = decide_msg(&signer, SAT, &f, w.now_ms());
        dev.conn.send(&decide).await;
        assert_eq!(
            tell(&mut dev.conn, &aid(&decide)).await,
            no(ActRefusal::NotAct),
            "{what}: decide"
        );
        let (review, withheld) = read_review(&mut dev.conn, &d.id).await;
        assert_eq!(review, None, "{what}: the read");
        assert_eq!(withheld, Some(ReviewWithheld::NotAccepted), "{what}");
        assert_no_text_delivered(&mut dev.conn, what).await;
    }
    w.assert_untouched(&before, "view and pending");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_act_device_not_accepted_on_the_mac_and_one_accepted_under_an_old_key_are_not_accepted_and_read_no_text(
) {
    let mut w = PW::new().await;
    let d = w.propose(approve_on(1));
    let card = w.card_now(&d.id).await;
    let f = Fields::of(&card, Answer::Approve, &digest_of(&approve_draft()));
    let before = w.records();

    // Act on the primary, never accepted on kobe.
    let mut ipad = w.add_device(IPAD, DeviceKind::Ipad, false).await;
    let start = start_msg(&ipad.signer(), SAT, w.now_ms());
    ipad.phone.conn.send(&start).await;
    assert_eq!(
        tell(&mut ipad.phone.conn, &aid(&start)).await,
        no(ActRefusal::NotAccepted)
    );
    let decide = decide_msg(&ipad.signer(), SAT, &f, w.now_ms());
    ipad.phone.conn.send(&decide).await;
    assert_eq!(
        tell(&mut ipad.phone.conn, &aid(&decide)).await,
        no(ActRefusal::NotAccepted)
    );
    let (review, withheld) = read_review(&mut ipad.phone.conn, &d.id).await;
    assert_eq!(
        (review, withheld),
        (None, Some(ReviewWithheld::NotAccepted))
    );
    assert_no_text_delivered(&mut ipad.phone.conn, "unaccepted").await;

    // The phone, accepted under its first key, takes Act again with a new one.
    w.admin
        .send(&ClientMsg::DeviceSetTier {
            request_id: request_id(),
            device: w.phone.id.clone(),
            tier: ActTierChange::Watch,
        })
        .await;
    w.phone
        .state("back on Watch", |s| s.tier == ActTier::Watch)
        .await;
    let new_key = DeviceKey::new();
    grant_act(&mut w.admin, &mut w.phone, &new_key).await;
    w.phone
        .state("no host accepting the new key", |s| s.hosts.is_empty())
        .await;
    let signer = Signer::new(&new_key, &w.phone.id);
    let decide = decide_msg(&signer, SAT, &f, w.now_ms());
    assert_eq!(w.run(&decide).await, no(ActRefusal::NotAccepted), "new key");
    let start = start_msg(&signer, SAT, w.now_ms());
    assert_eq!(w.run(&start).await, no(ActRefusal::NotAccepted));
    // Signed by the old key, still pinned on the Mac: not Act on the primary
    // any more under that key.
    let old = decide_msg(&w.signer(), SAT, &f, w.now_ms());
    let told = w.run(&old).await;
    assert_eq!(last(&told).0, ActState::Refused, "{told:?}");
    let (review, withheld) = read_review(&mut w.phone.conn, &d.id).await;
    assert_eq!(
        (review, withheld),
        (None, Some(ReviewWithheld::NotAccepted))
    );
    assert_no_text_delivered(&mut w.phone.conn, "old key").await;
    w.assert_untouched(&before, "not accepted");
}

// ═════════════════════════════════════════════════════════════════════════════
// 6. the switch
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_the_switch_off_both_verbs_are_perri_off_the_read_is_withheld_and_the_projection_says_switched_off(
) {
    let mut w = PW::with(Cfg {
        switch_on: false,
        ..Cfg::default()
    })
    .await;
    let a = w.propose(approve_on(1));
    let b = w.propose(approve_on(2));
    let p = projection(&mut w.phone.conn, "switched off", |p| {
        p.gate == PerriDeviceGate::SwitchedOff
    })
    .await;
    assert!(p.cards.is_empty(), "no card leaves the Mac: {p:?}");
    assert!(p.run.is_none());
    assert_eq!(p.queue_count, 0, "not even the queue's size");

    // Built from the record: the phone has no card to read it from.
    let card_a = nostromo::data::perri_decisions::device::device_card(
        &a,
        &nostromo::data::perri_decisions::device::Projection {
            is_protected: &|_: &str| false,
        },
    );
    let fa = Fields::of(&card_a, Answer::Approve, &digest_of(&approve_draft()));
    let before = w.records();
    assert_eq!(
        w.run(&w.start()).await,
        no(ActRefusal::PerriOff),
        "start while off"
    );
    let off_decide = w.decide(&fa);
    assert_eq!(
        w.run(&off_decide).await,
        no(ActRefusal::PerriOff),
        "decide while off"
    );
    assert_eq!(
        read_review(&mut w.phone.conn, &a.id).await,
        (None, Some(ReviewWithheld::PerriOff))
    );
    w.assert_untouched(&before, "switched off");

    // On: the cards come, the text is read, an answer is taken.
    w.sat.server.device_perri().set(true).unwrap();
    let card_a = w.card_now(&a.id).await;
    let card_b = w.card_now(&b.id).await;
    let (text, _) = read_review(&mut w.phone.conn, &a.id).await;
    assert_eq!(text, Some(approve_draft()));
    let fa = Fields::of(&card_a, Answer::Approve, &digest_of(&approve_draft()));
    assert_eq!(w.run(&w.decide(&fa)).await, yes(PHONE, Answer::Approve));
    w.settle().await;
    assert_eq!(w.gh.posts().len(), 1);

    // Off again, with b's card still on the phone's screen.
    w.sat.server.device_perri().set(false).unwrap();
    projection(&mut w.phone.conn, "switched off again", |p| {
        p.gate == PerriDeviceGate::SwitchedOff && p.cards.is_empty()
    })
    .await;
    let b_before = w.record(&b.id);
    let fb = Fields::of(&card_b, Answer::Approve, &digest_of(&approve_draft()));
    assert_eq!(w.run(&w.decide(&fb)).await, no(ActRefusal::PerriOff));
    assert_eq!(
        read_review(&mut w.phone.conn, &b.id).await,
        (None, Some(ReviewWithheld::PerriOff))
    );
    assert_eq!(w.record(&b.id), b_before, "b is as it was");
    assert_eq!(w.gh.posts().len(), 1, "nothing more posted");
    w.gh.verify();
}

// ── the switch's own verbs (the Mac's "Perri from devices") ──────────────────

type PerriSwitchState = (
    Option<bool>,
    Option<nostromo::ipc::protocol::DevicePerriError>,
);

fn perri_state_of(m: &ServerMsg) -> PerriSwitchState {
    match m {
        ServerMsg::DevicePerriState { enabled, error, .. } => (*enabled, *error),
        other => panic!("not a state: {other:?}"),
    }
}

/// `DevicePerriSet`, answered with the state frame for its request id.
async fn set_perri(app: &mut App, enabled: bool, nonce: Option<String>) -> PerriSwitchState {
    let rid = request_id();
    app.send(&ClientMsg::DevicePerriSet {
        request_id: rid.clone(),
        enabled,
        operator_nonce: nonce,
    })
    .await;
    let m = app
        .next_matching("the switch's state", move |m| {
            matches!(m, ServerMsg::DevicePerriState { request_id: Some(r), .. } if *r == rid)
        })
        .await;
    perri_state_of(&m)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_verified_app_with_its_nonce_changes_the_perri_switch_and_it_is_audited() {
    use nostromo::ipc::protocol::DevicePerriError as E;
    let mut w = PW::with(Cfg {
        switch_on: false,
        ..Cfg::default()
    })
    .await;
    let switch = Arc::clone(w.sat.server.device_perri());
    let refused = (None, Some(E::NotOperatorApp));

    // Without the connection's nonce, or with another's: nothing changes, and
    // the refusal does not say where the switch stands.
    assert_eq!(set_perri(&mut w.app, true, None).await, refused);
    let guess = Some("a-nonce-that-is-not-its-own".to_string());
    assert_eq!(set_perri(&mut w.app, true, guess).await, refused);

    // A plain local process, even with the app's nonce.
    let mut plain = Rig::unix_at(&w.sat.socket, vec![]).await;
    for msg in [
        ClientMsg::DevicePerriSet {
            request_id: "plain-set".into(),
            enabled: true,
            operator_nonce: Some(w.app.nonce.clone()),
        },
        ClientMsg::DevicePerriGet {
            request_id: "plain-get".into(),
        },
    ] {
        plain.send(&msg).await;
        let m = plain
            .next_matching("the refusal", |m| {
                matches!(m, ServerMsg::DevicePerriState { .. })
            })
            .await;
        assert_eq!(perri_state_of(&m), refused);
    }
    assert!(!switch.enabled());

    // The app with its nonce: applied, answered, audited, and announced to
    // another operator-app connection that asked.
    let mut follower = App::connect(&w.sat.socket).await;
    follower
        .send(&ClientMsg::DevicePerriGet {
            request_id: "follow".into(),
        })
        .await;
    let got = follower
        .next_matching("the state", |m| {
            matches!(m, ServerMsg::DevicePerriState { .. })
        })
        .await;
    assert_eq!(perri_state_of(&got), (Some(false), None));
    let nonce = Some(w.app.nonce.clone());
    assert_eq!(
        set_perri(&mut w.app, true, nonce.clone()).await,
        (Some(true), None)
    );
    assert!(switch.enabled());
    let announced = follower
        .next_matching("the announced state", |m| {
            matches!(
                m,
                ServerMsg::DevicePerriState {
                    request_id: None,
                    ..
                }
            )
        })
        .await;
    assert_eq!(perri_state_of(&announced), (Some(true), None));
    let day = chrono::Duration::days(1);
    let audit = w
        .sat
        .broker
        .audit()
        .read(
            Utc::now() - day..Utc::now() + day,
            &nostromo::approvals::audit::AuditFilter::default(),
        )
        .unwrap();
    let switched = audit
        .iter()
        .filter(|e| {
            matches!(
                &e.event,
                nostromo::approvals::audit::Event::DevicePerriSwitched { enabled: true, by }
                    if by == "operator_app"
            )
        })
        .count();
    assert_eq!(switched, 1, "one line for the one change");

    assert_eq!(
        set_perri(&mut w.app, false, nonce).await,
        (Some(false), None)
    );
    assert!(!switch.enabled());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_perri_switch_that_cannot_be_saved_applies_nothing() {
    use nostromo::ipc::protocol::DevicePerriError as E;
    let mut w = PW::with(Cfg {
        switch_on: false,
        ..Cfg::default()
    })
    .await;
    let switch = Arc::clone(w.sat.server.device_perri());
    // A directory sits where the file goes.
    let bad = w.sat.tmp.path().join("config-is-a-dir").join("config.toml");
    std::fs::create_dir_all(&bad).unwrap();
    switch.configure(false, Some(bad));
    let nonce = Some(w.app.nonce.clone());
    assert_eq!(
        set_perri(&mut w.app, true, nonce).await,
        (Some(false), Some(E::SaveFailed))
    );
    assert!(!switch.enabled());
}

// ═════════════════════════════════════════════════════════════════════════════
// 7. Perri off on that Mac
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn perri_disabled_on_the_satellite_is_perri_unavailable_for_both_verbs() {
    let mut w = PW::with(Cfg {
        perri_enabled: false,
        ..Cfg::default()
    })
    .await;
    let d = w.propose(approve_on(1));
    let p = projection(&mut w.phone.conn, "perri off", |p| {
        p.gate == PerriDeviceGate::PerriOff
    })
    .await;
    assert!(p.cards.is_empty() && p.run.is_none(), "{p:?}");
    let card = nostromo::data::perri_decisions::device::device_card(
        &d,
        &nostromo::data::perri_decisions::device::Projection {
            is_protected: &|_: &str| false,
        },
    );
    let f = Fields::of(&card, Answer::Approve, &digest_of(&approve_draft()));
    let before = w.records();
    assert_eq!(w.run(&w.start()).await, no(ActRefusal::PerriUnavailable));
    assert_eq!(w.run(&w.decide(&f)).await, no(ActRefusal::PerriUnavailable));
    let (review, withheld) = read_review(&mut w.phone.conn, &d.id).await;
    assert_eq!(review, None);
    assert_eq!(withheld, Some(ReviewWithheld::PerriOff));
    w.assert_untouched(&before, "perri disabled");
}

/// Over the status-read rate a read is refused in a word (`busy`), so the
/// phone never waits for an answer that will not come.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_read_in_a_burst_is_answered_and_those_over_the_rate_are_busy() {
    let mut w = PW::new().await;
    let d = w.propose(approve_on(1));
    w.card_now(&d.id).await;
    const SENT: usize = 20;
    for _ in 0..SENT {
        w.phone
            .conn
            .send(&ClientMsg::PerriReviewRead {
                host: SAT.into(),
                decision_id: d.id.clone(),
            })
            .await;
    }
    let (mut texts, mut busy) = (0, 0);
    for _ in 0..SENT {
        let m = w
            .phone
            .conn
            .next_matching("an answer to every read", |m| {
                text_of(m, &d.id).is_some() || matches!(m, ServerMsg::HostUnavailable { .. })
            })
            .await;
        match m {
            ServerMsg::HostUnavailable { host, reason } => {
                assert_eq!(
                    (host.as_str(), reason),
                    (SAT, nostromo::ipc::protocol::HostUnavailableReason::Busy)
                );
                busy += 1;
            }
            _ => texts += 1,
        }
    }
    assert!(texts >= 1, "the first reads are answered with the text");
    assert!(busy >= 1, "{SENT} at once is over the rate");
}

// ═════════════════════════════════════════════════════════════════════════════
// 7a. the primary's own checks of a read, with a satellite driven by hand: it
// refuses nothing itself, so only the primary stands between it and the phone
// ═════════════════════════════════════════════════════════════════════════════

/// A satellite socket the test answers for.
struct HandSat {
    ws: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
}

impl HandSat {
    async fn join(primary: &Rig) -> HandSat {
        let record = primary
            .registry
            .redeem_with_egress(
                SAT,
                DeviceKind::Satellite,
                Some(SatelliteAdmin::RevokeOnly),
                Some(Egress::Personal),
                None,
            )
            .expect("a satellite record");
        let mut req = format!("ws://127.0.0.1:{}/", primary.ws_port)
            .into_client_request()
            .unwrap();
        req.headers_mut().insert(
            "Authorization",
            HeaderValue::from_str(&format!("Bearer {}", record.token)).unwrap(),
        );
        let (ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
        let mut sat = HandSat { ws };
        sat.send(json!({"uplink": "client", "msg": {
            "type": "hello",
            "client_id": "hand-satellite",
            "protocol_version": PROTOCOL_VERSION,
            "role": {"kind": "satellite", "host": SAT, "egress": "personal"},
        }}))
        .await;
        sat.send(json!({"uplink": "client", "msg": {"type": "subscribe", "topics": []}}))
            .await;
        Rig::wait_until("the uplink to be admitted", || {
            primary.hub.router().is_connected(SAT)
        })
        .await;
        sat
    }

    async fn send(&mut self, frame: Value) {
        self.ws
            .send(Message::Text(frame.to_string()))
            .await
            .expect("send an uplink frame");
    }

    /// Report exactly these devices as accepted here.
    async fn accepts(&mut self, devices: &[(&str, &DeviceKey)]) {
        let accepted: Vec<Value> = devices
            .iter()
            .map(|(id, key)| json!({"device_id": id, "key_id": key.key_id()}))
            .collect();
        self.send(json!({"uplink": "client", "msg": {
            "type": "device_acceptances_report", "accepted": accepted,
        }}))
        .await;
    }

    /// The next review read routed here (its request id), if one comes within
    /// `within`.
    async fn next_read(&mut self, within: Duration) -> Option<String> {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            match tokio::time::timeout_at(deadline, self.ws.next()).await {
                Err(_) => return None,
                Ok(Some(Ok(Message::Text(t)))) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    if v["uplink"] == "request" && v["msg"]["type"] == "perri_review_read" {
                        return Some(v["id"].as_str().unwrap().to_string());
                    }
                }
                Ok(Some(Ok(_))) => {}
                Ok(other) => panic!("the primary closed the satellite's socket: {other:?}"),
            }
        }
    }

    /// Answer read `id` with the draft of `decision`.
    async fn answer(&mut self, id: &str, decision: &str) {
        let msg = ServerMsg::PerriReviewText {
            host: Some(SAT.into()),
            decision_id: decision.into(),
            review: Some(approve_draft()),
            withheld: None,
        };
        self.send(json!({"uplink": "reply", "id": id, "msg": serde_json::to_value(&msg).unwrap()}))
            .await;
    }
}

/// An accepted Act phone, its admin and the hand-driven satellite.
async fn by_hand() -> (Rig, Conn, Phone, DeviceKey, HandSat) {
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut phone = Phone::new(&primary, PHONE).await;
    let key = DeviceKey::new();
    grant_act(&mut admin, &mut phone, &key).await;
    let mut sat = HandSat::join(&primary).await;
    sat.accepts(&[(&phone.id, &key)]).await;
    phone
        .state("the host accepting", |s| s.hosts == [SAT])
        .await;
    (primary, admin, phone, key, sat)
}

async fn ask_read(conn: &mut Conn, decision: &str) {
    conn.send(&ClientMsg::PerriReviewRead {
        host: SAT.into(),
        decision_id: decision.into(),
    })
    .await;
}

async fn the_answer(conn: &mut Conn, id: &str) -> (Option<ReviewDraft>, Option<ReviewWithheld>) {
    let m = conn
        .next_matching("the answer to the read", |m| text_of(m, id).is_some())
        .await;
    text_of(&m, id).unwrap()
}

const A_READ_COMES: Duration = Duration::from_secs(10);
const NO_READ_COMES: Duration = Duration::from_millis(700);

/// A draft that comes back after the device lost its standing is not
/// delivered: the primary checks Act and the host's acceptance again when the
/// answer arrives, not only when the read was asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_draft_that_comes_back_after_the_device_lost_act_or_acceptance_is_not_delivered() {
    let refused = (None, Some(ReviewWithheld::NotAccepted));

    // Still entitled: the text, as the satellite sent it.
    let (_primary, mut admin, mut phone, _key, mut sat) = by_hand().await;
    let id = random_id();
    ask_read(&mut phone.conn, &id).await;
    let read = sat.next_read(A_READ_COMES).await.expect("the read");
    sat.answer(&read, &id).await;
    assert_eq!(
        the_answer(&mut phone.conn, &id).await,
        (Some(approve_draft()), None)
    );

    // An answer about another decision than the one asked for.
    let id = random_id();
    ask_read(&mut phone.conn, &id).await;
    let read = sat.next_read(A_READ_COMES).await.expect("the read");
    sat.answer(&read, &random_id()).await;
    assert_eq!(the_answer(&mut phone.conn, &id).await, refused, "binding");

    // Act taken back while the read is out.
    let id = random_id();
    ask_read(&mut phone.conn, &id).await;
    let read = sat.next_read(A_READ_COMES).await.expect("the read");
    admin
        .send(&ClientMsg::DeviceSetTier {
            request_id: request_id(),
            device: phone.id.clone(),
            tier: ActTierChange::Watch,
        })
        .await;
    phone
        .state("back on Watch", |s| s.tier == ActTier::Watch)
        .await;
    sat.answer(&read, &id).await;
    assert_eq!(the_answer(&mut phone.conn, &id).await, refused, "act");
    assert_no_text_delivered(&mut phone.conn, "act taken back").await;

    // The Mac stops accepting the device while the read is out.
    let (_primary, _admin, mut phone, _key, mut sat) = by_hand().await;
    let id = random_id();
    ask_read(&mut phone.conn, &id).await;
    let read = sat.next_read(A_READ_COMES).await.expect("the read");
    sat.accepts(&[]).await;
    phone
        .state("no host accepting", |s| s.hosts.is_empty())
        .await;
    sat.answer(&read, &id).await;
    assert_eq!(the_answer(&mut phone.conn, &id).await, refused, "accepted");
    assert_no_text_delivered(&mut phone.conn, "acceptance withdrawn").await;
}

/// The primary asks a satellite for no draft on behalf of a device that may
/// not read it: the read stops at the primary.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_by_a_device_without_act_or_not_accepted_never_reaches_the_satellite() {
    let (primary, mut admin, mut phone, key, mut sat) = by_hand().await;
    let refused = (None, Some(ReviewWithheld::NotAccepted));

    let mut view = connect_kind(&primary, "Viewing iPhone", DeviceKind::Iphone).await;
    let mut other = connect_kind(&primary, IPAD, DeviceKind::Ipad).await;
    let other_key = DeviceKey::new();
    grant_act(&mut admin, &mut other, &other_key).await;
    // The satellite even claims the View device: it holds no Act key here.
    sat.accepts(&[(&phone.id, &key), (&view.id, &DeviceKey::new())])
        .await;

    for (what, dev) in [("view", &mut view), ("not accepted", &mut other)] {
        let id = random_id();
        ask_read(&mut dev.conn, &id).await;
        assert_eq!(the_answer(&mut dev.conn, &id).await, refused, "{what}");
        assert_eq!(
            sat.next_read(NO_READ_COMES).await,
            None,
            "{what}: the satellite was asked for a draft"
        );
    }

    // The satellite is listening: the accepted phone's read does arrive.
    ask_read(&mut phone.conn, &random_id()).await;
    assert!(sat.next_read(A_READ_COMES).await.is_some());
}

// ═════════════════════════════════════════════════════════════════════════════
// 8. a work host
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_work_host_publishes_no_projection_the_primary_takes_none_and_both_verbs_are_egress_metadata(
) {
    let mut w = PW::with(Cfg {
        egress: Egress::Work,
        ..Cfg::default()
    })
    .await;
    let d = w.propose(approve_on(1));
    let card = nostromo::data::perri_decisions::device::device_card(
        &d,
        &nostromo::data::perri_decisions::device::Projection {
            is_protected: &|_: &str| false,
        },
    );
    let f = Fields::of(&card, Answer::Approve, &digest_of(&approve_draft()));
    let before = w.records();
    assert_eq!(w.run(&w.start()).await, no(ActRefusal::EgressMetadata));
    assert_eq!(w.run(&w.decide(&f)).await, no(ActRefusal::EgressMetadata));

    // A hand-written work host publishes a projection: the primary drops it.
    let mut work = raw_sat(&w.primary, ELSEWHERE, Egress::Work).await;
    let frame = |host: &str| ServerMsg::PerriDeviceState {
        host: Some(host.into()),
        gate: PerriDeviceGate::Open,
        queue_count: 3,
        run: None,
        decisions: vec![card.clone()],
        updated_at_ms: 1,
    };
    work.send(&UplinkFrame::Publish {
        msg: frame(ELSEWHERE),
    })
    .await;
    // And a personal one does, so the check above says something.
    let mut personal = raw_sat(&w.primary, "nagoya", Egress::Personal).await;
    personal
        .send(&UplinkFrame::Publish {
            msg: frame("nagoya"),
        })
        .await;
    w.phone
        .conn
        .next_matching("the personal host's projection", |m| {
            proj_of(m, "nagoya").is_some()
        })
        .await;
    // Past the satellite's own publisher's first second, and its debounce.
    tokio::time::sleep(Duration::from_secs(3)).await;
    w.phone.conn.sync().await;
    for m in &w.phone.conn.inbox {
        assert!(
            proj_of(m, SAT).is_none() && proj_of(m, ELSEWHERE).is_none(),
            "a work host's projection reached a device: {m:?}"
        );
    }
    w.assert_untouched(&before, "work host");
}

// ═════════════════════════════════════════════════════════════════════════════
// 9. a protected PR
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_protected_pr_withholds_reasoning_and_text_offers_only_leave_refuses_approve_and_takes_leave(
) {
    let mut w = PW::new().await;
    let d = w.propose(single(
        Recommendation::Approve,
        Some(approve_draft()),
        PHI_REPO,
        5,
    ));
    let card = w.card_now(&d.id).await;
    assert!(card.reasoning_withheld, "{card:?}");
    assert_eq!(card.reasoning, "");
    assert_eq!(card.answers, vec![Answer::Leave]);
    assert_eq!(card.review.text_withheld, Some(TextWithheld::Protected));
    assert!(card.prs[0].protected);
    assert_eq!(
        read_review(&mut w.phone.conn, &d.id).await,
        (None, Some(ReviewWithheld::Protected))
    );
    let before = w.records();
    // Approve, with the digest of exactly the draft that would post.
    let f = Fields::of(&card, Answer::Approve, &digest_of(&approve_draft()));
    assert_eq!(
        w.run(&w.decide(&f)).await,
        no_after_received(ActRefusal::NotAnswerable)
    );
    w.assert_untouched(&before, "protected approve");

    let f = Fields::of(&card, Answer::Leave, &leave_digest());
    assert_eq!(w.run(&w.decide(&f)).await, yes(PHONE, Answer::Leave));
    assert_eq!(w.record(&d.id).state, DecisionState::Left);
    assert!(w.gh.posts().is_empty(), "leave posts nothing");
    w.gh.verify();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_same_repo_exempted_by_phi_repos_exempt_behaves_like_any_other() {
    let mut w = PW::with(Cfg {
        phi_exempt: vec!["admin-portal".into()],
        ..Cfg::default()
    })
    .await;
    let d = w.propose(single(
        Recommendation::Approve,
        Some(approve_draft()),
        PHI_REPO,
        5,
    ));
    let card = w.card_now(&d.id).await;
    assert!(!card.reasoning_withheld, "{card:?}");
    assert_eq!(card.reasoning, "Small change with tests.");
    assert_eq!(card.answers, vec![Answer::Approve, Answer::Leave]);
    assert_eq!(card.review.text_withheld, None);
    let (text, withheld) = read_review(&mut w.phone.conn, &d.id).await;
    assert_eq!((text.clone(), withheld), (Some(approve_draft()), None));
    let f = Fields::of(&card, Answer::Approve, &digest_of(&text.unwrap()));
    assert_eq!(w.run(&w.decide(&f)).await, yes(PHONE, Answer::Approve));
    w.settle().await;
    assert_eq!(w.gh.posts().len(), 1);
    w.gh.verify();
}

// ═════════════════════════════════════════════════════════════════════════════
// 10. a secret in the draft
// ═════════════════════════════════════════════════════════════════════════════

fn with_secret(mut d: ReviewDraft) -> ReviewDraft {
    d.comments[0].body = format!("The token {SECRET_A} is in the fixture.");
    d
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_secret_in_a_comment_withholds_the_text_and_the_approve_that_posts_it_while_a_bare_approve_still_posts_bare(
) {
    let mut w = PW::new().await;
    let secret = with_secret(approve_draft());
    let d = w.propose(single(
        Recommendation::Approve,
        Some(secret.clone()),
        REPO,
        1,
    ));
    let card = w.card_now(&d.id).await;
    assert_eq!(card.review.text_withheld, Some(TextWithheld::Secret));
    assert_eq!(card.answers, vec![Answer::Leave], "Approve would post it");
    assert_eq!(
        read_review(&mut w.phone.conn, &d.id).await,
        (None, Some(ReviewWithheld::Secret))
    );
    let before = w.records();
    let f = Fields::of(&card, Answer::Approve, &digest_of(&secret));
    assert_eq!(
        w.run(&w.decide(&f)).await,
        no_after_received(ActRefusal::NotAnswerable)
    );
    w.assert_untouched(&before, "secret approve");

    // A request-changes decision whose draft holds the secret: Approve there
    // is a bare approval, which posts no text: offered, and posted bare.
    let rc = w.propose(single(
        Recommendation::RequestChanges,
        Some(with_secret(rc_draft())),
        REPO,
        2,
    ));
    let card = w.card_now(&rc.id).await;
    assert_eq!(card.review.text_withheld, Some(TextWithheld::Secret));
    assert_eq!(card.answers, vec![Answer::Approve, Answer::Leave]);
    let f = Fields::of(&card, Answer::Approve, &bare_digest());
    assert_eq!(w.run(&w.decide(&f)).await, yes(PHONE, Answer::Approve));
    w.settle().await;
    let posts = w.gh.posts();
    assert_eq!(posts.len(), 1);
    let body = posts[0].json();
    assert_eq!(body["event"], "APPROVE", "{body}");
    assert_eq!(body["body"], "", "{body}");
    assert!(body.get("comments").is_none(), "{body}");
    assert!(
        !String::from_utf8_lossy(&posts[0].body).contains(SECRET_A),
        "the secret never left"
    );
    w.gh.verify();
}

// ═════════════════════════════════════════════════════════════════════════════
// 11. a draft too long for a device
// ═════════════════════════════════════════════════════════════════════════════

/// An APPROVE draft whose body, comment bodies and paths come to `total` bytes.
fn draft_of_bytes(total: usize) -> ReviewDraft {
    let body_len = 16 * 1024;
    let mut left = total - body_len;
    let mut comments = Vec::new();
    let mut i = 0;
    while left > 0 {
        let path = format!("src/f{i:02}.rs");
        let room = (left - path.len()).min(4 * 1024);
        left -= path.len() + room;
        comments.push(InlineComment {
            path,
            line: 1,
            side: Side::Right,
            body: "c".repeat(room),
        });
        i += 1;
    }
    ReviewDraft {
        event: ReviewEvent::Approve,
        body: "b".repeat(body_len),
        comments,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_33_kib_draft_is_too_long_its_text_and_its_approve_are_withheld_and_32_kib_is_not() {
    let mut w = PW::new().await;
    let long = draft_of_bytes(33 * 1024);
    let d = w.propose(single(Recommendation::Approve, Some(long.clone()), REPO, 1));
    let card = w.card_now(&d.id).await;
    assert_eq!(card.review.text_withheld, Some(TextWithheld::TooLong));
    assert_eq!(card.answers, vec![Answer::Leave]);
    assert_eq!(
        read_review(&mut w.phone.conn, &d.id).await,
        (None, Some(ReviewWithheld::TooLong))
    );
    let before = w.records();
    let f = Fields::of(&card, Answer::Approve, &digest_of(&long));
    assert_eq!(
        w.run(&w.decide(&f)).await,
        no_after_received(ActRefusal::NotAnswerable)
    );
    w.assert_untouched(&before, "too long");

    // Exactly 32 KiB is sent, and its approve is offered.
    let fits = draft_of_bytes(32 * 1024);
    let ok = w.propose(single(Recommendation::Approve, Some(fits.clone()), REPO, 2));
    let card = w.card_now(&ok.id).await;
    assert_eq!(card.review.text_withheld, None);
    assert_eq!(card.answers, vec![Answer::Approve, Answer::Leave]);
    assert_eq!(
        read_review(&mut w.phone.conn, &ok.id).await,
        (Some(fits), None)
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// 12. the first answer wins
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_mac_and_the_phone_racing_post_once_and_the_loser_is_told_who_won() {
    let mut w = PW::new().await;
    let d = w.propose(approve_on(1));
    let card = w.card_now(&d.id).await;
    let f = Fields::of(&card, Answer::Approve, &digest_of(&approve_draft()));
    let msg = w.decide(&f);
    let id = aid(&msg);
    let engine = Arc::clone(&w.p.engine);
    let did = d.id.clone();
    let (sent, mac_result) = tokio::join!(w.phone.conn.send(&msg), async move {
        tokio::task::spawn_blocking(move || engine.answer(&did, Answer::Approve, mac(MAC_NAME)))
            .await
            .unwrap()
    });
    let () = sent;
    let story = tell(&mut w.phone.conn, &id).await;
    use nostromo::data::perri_decisions::AnswerResult;
    match mac_result {
        AnswerResult::Accepted => assert_eq!(
            last(&story),
            (
                ActState::AnsweredElsewhere,
                None,
                Some(MAC_NAME.into()),
                Some("approve".into()),
                None
            ),
            "the Mac won: {story:?}"
        ),
        AnswerResult::AnsweredElsewhere { by, answer } => {
            assert_eq!(by.name, PHONE, "the phone won");
            assert_eq!(answer, Answer::Approve);
            assert_eq!(story, yes(PHONE, Answer::Approve));
        }
        other => panic!("the Mac was told {other:?}"),
    }
    w.settle().await;
    assert_eq!(w.gh.posts().len(), 1, "exactly one POST");
    w.gh.verify();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_phone_and_an_ipad_racing_post_once_and_the_loser_is_told_who_won() {
    let mut w = PW::new().await;
    let mut ipad = w.add_device(IPAD, DeviceKind::Ipad, true).await;
    let d = w.propose(approve_on(1));
    let card = w.card_now(&d.id).await;
    let ipad_card = card_on(&mut ipad.phone.conn, &w.record(&d.id)).await;
    assert_eq!(ipad_card.card_digest, card.card_digest);
    let f = Fields::of(&card, Answer::Approve, &digest_of(&approve_draft()));
    let from_phone = w.decide(&f);
    let from_ipad = decide_msg(&ipad.signer(), SAT, &f, w.now_ms());
    let (_, _) = tokio::join!(
        w.phone.conn.send(&from_phone),
        ipad.phone.conn.send(&from_ipad)
    );
    let phone_story = tell(&mut w.phone.conn, &aid(&from_phone)).await;
    let ipad_story = tell(&mut ipad.phone.conn, &aid(&from_ipad)).await;
    let (pl, il) = (last(&phone_story), last(&ipad_story));
    let elsewhere = |by: &str| {
        (
            ActState::AnsweredElsewhere,
            None,
            Some(by.to_string()),
            Some("approve".to_string()),
            None,
        )
    };
    let answered = |by: &str| {
        (
            ActState::Answered,
            None,
            Some(by.to_string()),
            Some("approve".to_string()),
            None,
        )
    };
    assert!(
        (pl == answered(PHONE) && il == elsewhere(PHONE))
            || (il == answered(IPAD) && pl == elsewhere(IPAD)),
        "one winner, the other told it: phone {phone_story:?}, iPad {ipad_story:?}"
    );
    w.settle().await;
    assert_eq!(w.gh.posts().len(), 1, "exactly one POST");
    w.gh.verify();
}

// ═════════════════════════════════════════════════════════════════════════════
// 13. a left decision
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_left_decision_is_not_open_to_another_device_the_leavers_resend_reads_its_answer_and_the_mac_can_still_answer(
) {
    let mut w = PW::new().await;
    let mut ipad = w.add_device(IPAD, DeviceKind::Ipad, true).await;
    let d = w.propose(approve_on(1));
    let card = w.card_now(&d.id).await;
    let leave = w.decide(&Fields::of(&card, Answer::Leave, &leave_digest()));
    assert_eq!(w.run(&leave).await, yes(PHONE, Answer::Leave));
    assert_eq!(w.record(&d.id).state, DecisionState::Left);
    let before = w.records();

    // Another device, with the card it saw while it was open.
    let f = Fields::of(&card, Answer::Approve, &digest_of(&approve_draft()));
    let late = decide_msg(&ipad.signer(), SAT, &f, w.now_ms());
    ipad.phone.conn.send(&late).await;
    assert_eq!(
        tell(&mut ipad.phone.conn, &aid(&late)).await,
        no_after_received(ActRefusal::NotOpen)
    );
    // And the same device, with a new action id.
    let again = w.decide(&f);
    assert_eq!(w.run(&again).await, no_after_received(ActRefusal::NotOpen));
    w.assert_untouched(&before, "left");

    // The leaver's own resend: its recorded answer.
    assert_eq!(
        w.run(&leave).await,
        vec![(
            ActState::Answered,
            None,
            Some(PHONE.into()),
            Some("leave".into()),
            None
        )]
    );
    // The Mac can still answer it.
    assert_eq!(
        w.p.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME)),
        nostromo::data::perri_decisions::AnswerResult::Accepted
    );
    w.settle().await;
    assert_eq!(w.gh.posts().len(), 1);
    w.gh.verify();
}

// ═════════════════════════════════════════════════════════════════════════════
// 14. stale, discuss, skip
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stale_decision_is_decision_stale_discuss_offers_only_leave_and_skip_offers_nothing() {
    let mut w = PW::new().await;
    let stale = w.propose(approve_on(1));
    let discuss = w.propose(single(Recommendation::Discuss, None, REPO, 2));
    let skip = w.propose(single(Recommendation::Skip, None, REPO, 3));
    let stale_card = w.card_now(&stale.id).await;

    // The PR's head moved.
    let moved = PrQueueItem {
        head_sha: head('f'),
        ..fakes::item_in(REPO, 1)
    };
    assert_eq!(
        w.store()
            .observe_queue(&[moved, fakes::item_in(REPO, 2), fakes::item_in(REPO, 3)]),
        1
    );
    assert_eq!(w.record(&stale.id).state, DecisionState::Stale);
    let before = w.records();
    let f = Fields::of(&stale_card, Answer::Approve, &digest_of(&approve_draft()));
    assert_eq!(
        w.run(&w.decide(&f)).await,
        no_after_received(ActRefusal::DecisionStale)
    );

    let discuss_card = w.card_now(&discuss.id).await;
    assert_eq!(discuss_card.answers, vec![Answer::Leave]);
    let f = Fields::of(&discuss_card, Answer::Approve, &bare_digest());
    assert_eq!(
        w.run(&w.decide(&f)).await,
        no_after_received(ActRefusal::NotAnswerable)
    );
    let f = Fields::of(&discuss_card, Answer::RequestChanges, &bare_digest());
    assert_eq!(
        w.run(&w.decide(&f)).await,
        no_after_received(ActRefusal::NotAnswerable)
    );

    let skip_card = w.card_now(&skip.id).await;
    assert_eq!(skip_card.state, DecisionState::Left);
    assert!(skip_card.answers.is_empty());
    let f = Fields::of(&skip_card, Answer::Leave, &leave_digest());
    assert_eq!(
        w.run(&w.decide(&f)).await,
        no_after_received(ActRefusal::NotOpen)
    );
    w.assert_untouched(&before, "stale, discuss, skip");

    let f = Fields::of(&discuss_card, Answer::Leave, &leave_digest());
    assert_eq!(w.run(&w.decide(&f)).await, yes(PHONE, Answer::Leave));
    assert!(w.gh.posts().is_empty());
}

// ═════════════════════════════════════════════════════════════════════════════
// 15. replays
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replayed_decide_reads_its_record_a_re_signed_one_is_answered_elsewhere_by_this_device_and_after_a_leave_not_open(
) {
    let mut w = PW::new().await;
    let d = w.propose(approve_on(1));
    let card = w.card_now(&d.id).await;
    let f = Fields::of(&card, Answer::Approve, &digest_of(&approve_draft()));
    let msg = w.decide(&f);
    assert_eq!(w.run(&msg).await, yes(PHONE, Answer::Approve));
    w.settle().await;
    assert_eq!(w.gh.posts().len(), 1);

    // The same frame again: its record, no second POST.
    assert_eq!(
        w.run(&msg).await,
        vec![(
            ActState::Answered,
            None,
            Some(PHONE.into()),
            Some("approve".into()),
            None
        )]
    );
    // The same fields under a new action id: answered, by this device.
    let resigned = w.decide(&f);
    assert_eq!(
        last(&w.run(&resigned).await),
        (
            ActState::AnsweredElsewhere,
            None,
            Some(PHONE.into()),
            Some("approve".into()),
            None
        )
    );
    w.settle().await;
    assert_eq!(w.gh.posts().len(), 1, "no second POST");

    // After this device's leave, a new id with the same fields: not open.
    let l = w.propose(approve_on(2));
    let card = w.card_now(&l.id).await;
    let fl = Fields::of(&card, Answer::Leave, &leave_digest());
    assert_eq!(w.run(&w.decide(&fl)).await, yes(PHONE, Answer::Leave));
    assert_eq!(
        w.run(&w.decide(&fl)).await,
        no_after_received(ActRefusal::NotOpen)
    );
    assert_eq!(w.gh.posts().len(), 1);
    w.gh.verify();
}

// ═════════════════════════════════════════════════════════════════════════════
// 16. a refusal is final
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_decide_resent_with_the_same_action_id_after_the_condition_clears_is_the_same_refusal(
) {
    let mut w = PW::new().await;
    let d = w.propose(approve_on(1));
    let card = w.card_now(&d.id).await;
    let f = Fields::of(&card, Answer::Approve, &digest_of(&approve_draft()));

    // Refused by the satellite: the switch is off.
    w.sat.server.device_perri().set(false).unwrap();
    projection(&mut w.phone.conn, "off", |p| {
        p.gate == PerriDeviceGate::SwitchedOff
    })
    .await;
    let msg = w.decide(&f);
    assert_eq!(w.run(&msg).await, no(ActRefusal::PerriOff));
    w.sat.server.device_perri().set(true).unwrap();
    w.card_now(&d.id).await;
    let before = w.records();
    assert_eq!(
        last(&w.run(&msg).await),
        (
            ActState::Refused,
            Some(ActRefusal::PerriOff),
            None,
            None,
            None
        ),
        "the same frame, the switch on again"
    );
    w.assert_untouched(&before, "satellite refusal resent");

    // Refused by the primary: the iPad is not accepted on kobe yet.
    let mut ipad = w.add_device(IPAD, DeviceKind::Ipad, false).await;
    let from_ipad = decide_msg(&ipad.signer(), SAT, &f, w.now_ms());
    ipad.phone.conn.send(&from_ipad).await;
    assert_eq!(
        tell(&mut ipad.phone.conn, &aid(&from_ipad)).await,
        no(ActRefusal::NotAccepted)
    );
    w.app
        .accept_and_check(&ipad.phone.id, &ipad.key, true)
        .await;
    ipad.phone
        .state("the host accepting", |s| s.hosts == [SAT])
        .await;
    ipad.phone.conn.send(&from_ipad).await;
    assert_eq!(
        tell(&mut ipad.phone.conn, &aid(&from_ipad)).await,
        no(ActRefusal::NotAccepted),
        "the same frame, accepted now"
    );
    w.assert_untouched(&before, "primary refusal resent");

    // A new action id is a new action.
    assert_eq!(w.run(&w.decide(&f)).await, yes(PHONE, Answer::Approve));
}

// ═════════════════════════════════════════════════════════════════════════════
// 17. starting a review
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_start_from_the_same_device_another_device_or_the_mac_finds_the_one_run() {
    let mut w = PW::new().await;
    let mut ipad = w.add_device(IPAD, DeviceKind::Ipad, true).await;
    let first = w.run(&w.start()).await;
    let (state, _, _, _, run_id) = last(&first);
    assert_eq!(state, ActState::RunStarted, "{first:?}");
    let run_id = run_id.expect("the run's id");
    assert!(nostromo::data::perri_decisions::valid_id(&run_id));

    let again = w.run(&w.start()).await;
    assert_eq!(
        last(&again),
        (
            ActState::RunInProgress,
            None,
            None,
            None,
            Some(run_id.clone())
        )
    );
    let from_ipad = start_msg(&ipad.signer(), SAT, w.now_ms());
    ipad.phone.conn.send(&from_ipad).await;
    assert_eq!(
        last(&tell(&mut ipad.phone.conn, &aid(&from_ipad)).await),
        (
            ActState::RunInProgress,
            None,
            None,
            None,
            Some(run_id.clone())
        )
    );
    assert_eq!(
        w.p.runner.start(StartedBy::mac(MAC_NAME)).await,
        StartOutcome::AlreadyRunning {
            run_id: run_id.clone()
        }
    );
    let p = projection(&mut w.phone.conn, "the run on the card", |p| {
        p.run
            .as_ref()
            .is_some_and(|r| r.run_id == run_id && r.state == RunState::Running)
    })
    .await;
    assert_eq!(p.run.unwrap().started_by.name, PHONE);
    assert_eq!(w.p.host.spawns().len(), 1, "one session");
    assert_eq!(w.p.host.sends().len(), 1, "one prompt");
    w.gh.verify();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_on_a_mac_whose_mac_started_first_is_in_progress_with_its_run_id() {
    let mut w = PW::new().await;
    let run_id = match w.p.runner.start(StartedBy::mac(MAC_NAME)).await {
        StartOutcome::Started { run_id } => run_id,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        last(&w.run(&w.start()).await),
        (ActState::RunInProgress, None, None, None, Some(run_id))
    );
    assert_eq!(w.p.host.spawns().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_whose_preflight_fails_is_run_started_then_the_run_fails_github_unreachable_within_5_s(
) {
    let mut w = PW::new().await;
    w.gh.set_user_down(true);
    let told = w.run(&w.start()).await;
    let (state, _, _, _, run_id) = last(&told);
    assert_eq!(state, ActState::RunStarted, "{told:?}");
    let run_id = run_id.unwrap();
    let p = tokio::time::timeout(
        Duration::from_secs(5),
        projection(&mut w.phone.conn, "the run failed", |p| {
            p.run.as_ref().is_some_and(|r| {
                r.run_id == run_id
                    && r.state == RunState::Failed
                    && r.failure == Some(RunFailure::GithubUnreachable)
            })
        }),
    )
    .await
    .expect("failed: github_unreachable within 5 s");
    assert!(p.run.is_some());
    assert!(w.p.host.spawns().is_empty(), "nothing spawned");
    assert!(w.gh.posts().is_empty());
}

// ═════════════════════════════════════════════════════════════════════════════
// 18. no merge, ever
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crafted_merge_approve_and_merge_or_comment_answer_is_malformed() {
    let mut w = PW::new().await;
    let d = w.propose(approve_on(1));
    let card = w.card_now(&d.id).await;
    let before = w.records();
    for word in ["merge", "approve_and_merge", "comment"] {
        // Signed over exactly the word it carries.
        let id = fresh_action_id();
        let body = format!(
            "{}\n{}\n{}\n{word}\n{}",
            card.id,
            card.card_digest,
            digest_of(&approve_draft()),
            card.nonce
        );
        let proof = w
            .signer()
            .proof("perri_decide", SAT, PERRI, body.as_bytes(), &id, w.now_ms());
        let frame = json!({
            "type": "device_act_perri_decide",
            "host": SAT,
            "decision_id": card.id,
            "card_digest": card.card_digest,
            "review_digest": digest_of(&approve_draft()),
            "nonce": card.nonce,
            "answer": word,
            "proof": proof,
        });
        w.phone.conn.send_text(frame.to_string()).await;
        assert_eq!(
            tell(&mut w.phone.conn, &id).await,
            no(ActRefusal::Malformed),
            "{word}"
        );
    }
    w.assert_untouched(&before, "crafted answers");
}

// ═════════════════════════════════════════════════════════════════════════════
// 19. a batch
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_batch_approve_posts_one_bare_approval_per_member_and_writes_one_approved_pr_line() {
    let mut w = PW::new().await;
    let d = w.propose(batch_of(&[11, 12, 13]));
    let card = w.card_now(&d.id).await;
    assert_eq!(card.answers, vec![Answer::Approve, Answer::Leave]);
    let msg = w.decide(&Fields::of(&card, Answer::Approve, &bare_digest()));
    assert_eq!(w.run(&msg).await, yes(PHONE, Answer::Approve));
    w.settle().await;

    let posts = w.gh.posts();
    let mut numbers: Vec<String> = posts.iter().map(|p| p.path.clone()).collect();
    numbers.sort();
    assert_eq!(
        numbers,
        vec![
            format!("/repos/{REPO}/pulls/11/reviews"),
            format!("/repos/{REPO}/pulls/12/reviews"),
            format!("/repos/{REPO}/pulls/13/reviews"),
        ]
    );
    for p in &posts {
        let b = p.json();
        assert_eq!(b["event"], "APPROVE", "{b}");
        assert_eq!(b["body"], "", "{b}");
        assert!(b.get("comments").is_none(), "{b}");
        assert_eq!(b["commit_id"], head('b'));
    }
    assert_eq!(w.record(&d.id).state, DecisionState::Posted);

    let id = aid(&msg);
    let approved: Vec<_> = w
        .sat_lines()
        .into_iter()
        .filter(|e| e.action_id == id && e.result == Some(ActState::Answered))
        .collect();
    assert_eq!(approved.len(), 1, "{approved:?}");
    assert_eq!(approved[0].kind, ActivityKind::ApprovedPr);
    assert_eq!(
        approved[0].focus_label.as_deref(),
        Some("3 dependency bumps")
    );
    w.gh.verify();
}

// ═════════════════════════════════════════════════════════════════════════════
// 20. recorded before anything is done
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_decide_that_cannot_be_recorded_durably_touches_nothing() {
    let mut w = PW::new().await;
    let d = w.propose(approve_on(1));
    let card = w.card_now(&d.id).await;
    let before = w.records();
    // The satellite's Device activity log can no longer be written.
    let log = sat_log(&w.sat);
    let _ = std::fs::remove_file(&log);
    std::fs::create_dir_all(&log).unwrap();
    let f = Fields::of(&card, Answer::Approve, &digest_of(&approve_draft()));
    let told = w.run(&w.decide(&f)).await;
    assert_eq!(last(&told).0, ActState::Refused, "{told:?}");
    assert!(
        !told.iter().any(|t| t.0 == ActState::Received),
        "never told received: {told:?}"
    );
    w.assert_untouched(&before, "unrecorded");
}

// ═════════════════════════════════════════════════════════════════════════════
// 21. B5: a silent uplink is marked away
// ═════════════════════════════════════════════════════════════════════════════

mod silent_uplink {
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf};
    use tokio::net::TcpStream;
    use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

    pub type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

    /// The library's socket as plain bytes: it would answer pings itself.
    pub struct Raw(pub Ws);

    impl AsyncRead for Raw {
        fn poll_read(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            Pin::new(self.get_mut().0.get_mut()).poll_read(cx, buf)
        }
    }

    impl AsyncWrite for Raw {
        fn poll_write(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            Pin::new(self.get_mut().0.get_mut()).poll_write(cx, buf)
        }
        fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(self.get_mut().0.get_mut()).poll_flush(cx)
        }
        fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(self.get_mut().0.get_mut()).poll_shutdown(cx)
        }
    }

    /// Read every frame the primary writes and answer none (pings included).
    pub fn swallow(ws: Ws) -> (std::os::fd::RawFd, tokio::task::JoinHandle<()>) {
        let fd = match ws.get_ref() {
            MaybeTlsStream::Plain(tcp) => {
                tcp.set_nodelay(true).expect("TCP_NODELAY");
                std::os::fd::AsRawFd::as_raw_fd(tcp)
            }
            _ => panic!("a plain TCP socket"),
        };
        let mut raw = Raw(ws);
        let reader = tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            while let Ok(n) = raw.read(&mut buf).await {
                if n == 0 {
                    return;
                }
            }
        });
        (fd, reader)
    }

    /// Send the ACK the client kernel holds back (`tests/ws_heartbeat.rs`).
    pub fn quickack(fd: std::os::fd::RawFd) {
        #[cfg(target_os = "linux")]
        {
            let one: libc::c_int = 1;
            // SAFETY: a plain setsockopt on a descriptor the reader keeps open,
            // with a pointer to a live c_int of the size passed.
            unsafe {
                libc::setsockopt(
                    fd,
                    libc::IPPROTO_TCP,
                    libc::TCP_QUICKACK,
                    std::ptr::addr_of!(one).cast(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = fd;
    }
}

#[tokio::test]
async fn b5_a_satellite_whose_uplink_goes_silent_is_marked_away_in_the_hosts_frame_within_two_minutes(
) {
    let primary = Rig::new().await;
    let record = primary
        .registry
        .redeem_with_egress(
            SAT,
            DeviceKind::Satellite,
            Some(SatelliteAdmin::RevokeOnly),
            Some(Egress::Personal),
            None,
        )
        .expect("a satellite record");
    let mut req = format!("ws://127.0.0.1:{}/", primary.ws_port)
        .into_client_request()
        .unwrap();
    req.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {}", record.token)).unwrap(),
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    let envelope = |msg: Value| Message::Text(json!({"uplink": "client", "msg": msg}).to_string());
    ws.send(envelope(json!({
        "type": "hello",
        "client_id": "silent-satellite",
        "protocol_version": PROTOCOL_VERSION,
        "role": {"kind": "satellite", "host": SAT, "egress": "personal"},
    })))
    .await
    .unwrap();
    ws.send(envelope(json!({"type": "subscribe", "topics": []})))
        .await
        .unwrap();
    Rig::wait_until("the uplink to be admitted", || {
        primary.hub.router().is_connected(SAT)
    })
    .await;
    let mut hosts = primary.server.tx.subscribe();

    // From here the satellite reads and never answers; time moves only here.
    tokio::time::pause();
    let (fd, reader) = silent_uplink::swallow(ws);
    let start = tokio::time::Instant::now();
    let mut away_at = None;
    while start.elapsed() <= Duration::from_secs(120) && away_at.is_none() {
        tokio::time::advance(Duration::from_secs(1)).await;
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        silent_uplink::quickack(fd);
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        while let Ok(m) = hosts.try_recv() {
            if let ServerMsg::Hosts { hosts } = m {
                if !hosts.iter().any(|h| h.name == SAT) {
                    away_at = Some(start.elapsed());
                }
            }
        }
    }
    reader.abort();
    let at = away_at.expect("a hosts frame without the silent satellite within 2 minutes");
    assert!(at <= Duration::from_secs(120), "away at {at:?}");
    assert!(!primary.hub.router().is_connected(SAT));
}

// ═════════════════════════════════════════════════════════════════════════════
// 22. other kinds, auto mode's answer, a skip note
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_watch_holding_act_and_an_apple_tv_are_refused_both_verbs_and_the_read() {
    let w = PW::new().await;
    let d = w.propose(approve_on(1));
    let before = w.records();

    // A watch, on Act with its own key, over the only transport it has.
    let wrist = watch::mint_watch(&w.primary, "Apple Watch");
    let wkey = watch::DeviceKey::new();
    watch::grant_act_in_registry(&w.primary, &wrist.device_id, &wkey);
    let card = nostromo::data::perri_decisions::device::device_card(
        &d,
        &nostromo::data::perri_decisions::device::Projection {
            is_protected: &|_: &str| false,
        },
    );
    let f = Fields::of(&card, Answer::Approve, &digest_of(&approve_draft()));
    let body = f.body();
    let sign = |kind: &str, body: &[u8]| {
        let id = fresh_action_id();
        let at = real_now_ms();
        ActProof {
            action_id: id.clone(),
            created_at_ms: at,
            sig: wkey.sign(&canonical(
                kind,
                &wrist.device_id,
                SAT,
                PERRI,
                &id,
                at,
                body,
            )),
        }
    };
    let verbs = [
        ClientMsg::DeviceActPerriStart {
            host: SAT.into(),
            proof: sign("perri_start", b"perri_start"),
        },
        ClientMsg::DeviceActPerriDecide {
            host: SAT.into(),
            decision_id: f.id.clone(),
            card_digest: f.card_digest.clone(),
            review_digest: f.review_digest.clone(),
            nonce: f.nonce.clone(),
            answer: f.answer,
            proof: sign("perri_decide", body.as_bytes()),
        },
        ClientMsg::PerriReviewRead {
            host: SAT.into(),
            decision_id: d.id.clone(),
        },
    ];
    for msg in &verbs {
        let http = watch::exchange(
            w.primary.ws_port,
            &watch::post(
                "/v1/watch/act",
                Some(&wrist.token),
                &serde_json::to_string(msg).unwrap(),
            ),
        )
        .await;
        assert_eq!(http.status, 400, "{msg:?}: {}", http.text());
        assert_eq!(http.error(), "not_allowed", "{msg:?}");
    }
    // An Apple TV may send none of them, whatever its transport.
    for msg in &verbs {
        assert!(
            !nostromo::ipc::peer::kind_allows(DeviceKind::AppleTv, msg),
            "an Apple TV was allowed {msg:?}"
        );
    }
    w.assert_untouched(&before, "watch and TV");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_auto_posted_decision_projects_auto_with_the_card_digest_it_had_and_an_auto_skip_changes_no_digest(
) {
    let mut w = PW::with(Cfg {
        auto_armed: true,
        ..Cfg::default()
    })
    .await;
    let d = w.propose(approve_on(1));
    let before = w.card_now(&d.id).await;
    assert_eq!(
        w.p.engine.answer_auto(&d.id, "grant-7"),
        nostromo::data::perri_decisions::AutoAnswerResult::Accepted(Answer::Approve)
    );
    w.settle().await;
    assert_eq!(w.record(&d.id).state, DecisionState::Posted);
    let after = w.card_now(&d.id).await;
    let answered = after.answered.clone().expect("answered");
    assert_eq!(answered.by.kind, AnsweredByKind::Auto);
    assert_eq!(after.card_digest, before.card_digest);
    assert!(after.answers.is_empty());

    let s = w.propose(approve_on(2));
    let before = w.card_now(&s.id).await;
    w.store()
        .set_auto_skip(&s.id, AutoSkip::LowConfidence)
        .unwrap();
    let rec = w.record(&s.id);
    let after = projection(&mut w.phone.conn, "the skip note", |p| {
        p.cards
            .iter()
            .any(|c| c.id == rec.id && c.auto_skip == Some(AutoSkip::LowConfidence))
    })
    .await;
    let after = after.cards.into_iter().find(|c| c.id == s.id).unwrap();
    assert_eq!(after.card_digest, before.card_digest);
    // And a phone that signed before the note is still taken.
    let f = Fields::of(&before, Answer::Approve, &digest_of(&approve_draft()));
    assert_eq!(w.run(&w.decide(&f)).await, yes(PHONE, Answer::Approve));
}
