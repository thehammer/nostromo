//! Perri's review decisions, the posting engine, against a fake GitHub
//! (`wiremock`): exactly the review an answer implies is posted, once, under
//! the operator's identity, or nothing is posted and the decision says why.
//!
//! The fake answers only the routes the engine may use (`GET /user`, the pull,
//! its reviews, the head's check runs and combined status, and the review
//! POST). Any other route or method (a merge, GraphQL, PUT/PATCH/DELETE) is
//! recorded and fails the test in `Fake::verify`, which every test calls. The
//! engine is handed the fake's URI as its API base and a fake credential, so a
//! request that went anywhere else (api.github.com) would be missing from the
//! fake's log and the test's POST counts would fail.
//!
//! The fake stamps reviews the way GitHub does: `submitted_at` in whole
//! seconds (`2026-12-25T10:00:00Z`).
//!
//! The default rig's auto gate is never armed (production's `NeverArmed`), so
//! every person-answered test also proves a Mac answer does not consult the
//! auto gate.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use nostromo::data::perri_decisions::digest::review_digest;
use nostromo::data::perri_decisions::post::{
    mac, post_body, EngineConfig, PostEventPr, PostEventTrigger, TokenSource,
};
use nostromo::data::perri_decisions::store::{
    AnswerResult, AutoAnswerResult, DecisionStore, NewDecision,
};
use nostromo::data::perri_decisions::{
    random_id, review_for, Answer, AnsweredBy, AnsweredByKind, AutoGate, AutoSkip, BatchLabel,
    Confidence, DecisionKind, DecisionPr, DecisionState, Engine, FindingCounts, InlineComment,
    NeverArmed, NotPosted, PerriDecision, PostEvent, PostTrigger, PostedReview, PrResult,
    Recommendation, ReviewDraft, ReviewEvent, Side,
};
use nostromo::data::perri_queue::{CiState, PrQueueItem};

/// The token's own login on the fake.
const ME: &str = "operator-login";
/// This host's name (`by.name` for github and auto).
const HOST: &str = "nostromo-host";
/// The Mac that answers.
const MAC_NAME: &str = "desk-mac";
const CRED: &str = "ghp_FakePerriDecisionsCredential00000";
const UA: &str = "nostromd perri-decisions";
const REPO: &str = "acme/web";
const GRANT: &str = "grant-7";

// ── the fake GitHub ───────────────────────────────────────────────────────────

/// How the fake answers the next review POST.
#[derive(Clone, Debug)]
enum PostReply {
    /// 200, and the review is on GitHub afterwards (an own review on the head).
    Created,
    /// 200, but no review appears in the list afterwards.
    CreatedSilently,
    /// This status (and headers), nothing created.
    Status(u16, Vec<(&'static str, &'static str)>),
}

#[derive(Clone, Debug)]
struct FakePr {
    state: String,
    merged: bool,
    head: String,
    author: String,
    reviews: Vec<Value>,
    check_runs: Vec<Value>,
    statuses: Vec<Value>,
    /// Answer the reviews list with this status instead.
    reviews_status: Option<u16>,
}

#[derive(Clone, Debug)]
struct Rec {
    method: String,
    path: String,
    host: String,
    ua: Option<String>,
    auth: Option<String>,
    body: Vec<u8>,
}

impl Rec {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("a JSON body")
    }
}

#[derive(Default)]
struct State {
    prs: HashMap<(String, u64), FakePr>,
    post_replies: VecDeque<PostReply>,
    requests: Vec<Rec>,
    unexpected: Vec<String>,
    created: Vec<u64>,
    next_id: u64,
    /// Text the fake puts in every free-text field it returns.
    canary: Option<String>,
    /// Read this file when the first request arrives.
    snapshot_file: Option<PathBuf>,
    snapshot: Option<Option<Vec<u8>>>,
}

fn github_time(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn green_runs() -> Vec<Value> {
    vec![json!({"name": "ci", "status": "completed", "conclusion": "success"})]
}

fn green_statuses() -> Vec<Value> {
    vec![json!({"context": "ci/legacy", "state": "success"})]
}

/// `owner/name` and the number of a PR route.
fn pr_key(owner: &str, name: &str, num: &str) -> Option<(String, u64)> {
    Some((format!("{owner}/{name}"), num.parse().ok()?))
}

struct GithubResponder(Arc<Mutex<State>>);

impl Respond for GithubResponder {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let mut st = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if st.requests.is_empty() {
            if let Some(p) = st.snapshot_file.clone() {
                st.snapshot = Some(std::fs::read(p).ok());
            }
        }
        let header = |n: &str| {
            req.headers
                .get(n)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let path = req.url.path().to_string();
        let method = req.method.as_str().to_string();
        st.requests.push(Rec {
            method: method.clone(),
            path: path.clone(),
            host: req.url.host_str().unwrap_or("").to_string(),
            ua: header("user-agent"),
            auth: header("authorization"),
            body: req.body.clone(),
        });
        let canary = st
            .canary
            .clone()
            .unwrap_or_else(|| "fake github text".into());
        let query = |k: &str| -> Option<usize> {
            req.url
                .query_pairs()
                .find(|(name, _)| name == k)
                .and_then(|(_, v)| v.parse().ok())
        };
        let ok = |v: Value| ResponseTemplate::new(200).set_body_json(v);
        let not_found =
            || ResponseTemplate::new(404).set_body_json(json!({"message": "Not Found"}));
        let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        let unexpected = |st: &mut State| {
            st.unexpected.push(format!("{method} {path}"));
            ResponseTemplate::new(418)
        };
        match (method.as_str(), segs.as_slice()) {
            ("GET", ["user"]) => ok(json!({"login": ME, "id": 1, "name": canary})),
            ("GET", ["repos", o, n, "pulls", num]) => {
                let Some(k) = pr_key(o, n, num) else {
                    return unexpected(&mut *st);
                };
                match st.prs.get(&k) {
                    None => not_found(),
                    Some(p) => ok(json!({
                        "number": k.1,
                        "state": p.state,
                        "merged": p.merged,
                        "title": canary,
                        "body": canary,
                        "head": {"sha": p.head, "ref": "feature"},
                        "base": {"ref": "main"},
                        "user": {"login": p.author},
                    })),
                }
            }
            ("GET", ["repos", o, n, "pulls", num, "reviews"]) => {
                let Some(k) = pr_key(o, n, num) else {
                    return unexpected(&mut *st);
                };
                let page = query("page").unwrap_or(1).max(1);
                let per = query("per_page").unwrap_or(30);
                match st.prs.get(&k) {
                    None => not_found(),
                    Some(p) => match p.reviews_status {
                        Some(s) => {
                            ResponseTemplate::new(s).set_body_json(json!({"message": canary}))
                        }
                        None => ok(Value::Array(
                            p.reviews
                                .iter()
                                .skip((page - 1) * per)
                                .take(per)
                                .cloned()
                                .collect(),
                        )),
                    },
                }
            }
            ("POST", ["repos", o, n, "pulls", num, "reviews"]) => {
                let Some(k) = pr_key(o, n, num) else {
                    return unexpected(&mut *st);
                };
                if !st.prs.contains_key(&k) {
                    return not_found();
                }
                let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
                let reply = st.post_replies.pop_front().unwrap_or(PostReply::Created);
                match reply {
                    PostReply::Created | PostReply::CreatedSilently => {
                        st.next_id += 1;
                        let id = 9000 + st.next_id;
                        st.created.push(id);
                        let state = match body["event"].as_str() {
                            Some("REQUEST_CHANGES") => "CHANGES_REQUESTED",
                            _ => "APPROVED",
                        };
                        if matches!(reply, PostReply::Created) {
                            let p = st.prs.get_mut(&k).unwrap();
                            p.reviews.push(json!({
                                "id": id,
                                "user": {"login": ME},
                                "commit_id": body["commit_id"],
                                "submitted_at": github_time(Utc::now()),
                                "state": state,
                                "body": body["body"],
                            }));
                        }
                        ok(json!({"id": id, "state": state, "body": canary}))
                    }
                    PostReply::Status(code, headers) => {
                        let mut t = ResponseTemplate::new(code).set_body_json(json!({
                            "message": canary,
                            "documentation_url": "https://docs.github.com/rest",
                        }));
                        for (h, v) in headers {
                            t = t.insert_header(h, v);
                        }
                        t
                    }
                }
            }
            ("GET", ["repos", o, n, "commits", sha, "check-runs"]) => {
                let repo = format!("{o}/{n}");
                let runs: Vec<Value> = st
                    .prs
                    .iter()
                    .find(|((r, _), p)| *r == repo && p.head == *sha)
                    .map(|(_, p)| p.check_runs.clone())
                    .unwrap_or_default();
                ok(json!({"total_count": runs.len(), "check_runs": runs}))
            }
            ("GET", ["repos", o, n, "commits", sha, "status"]) => {
                let repo = format!("{o}/{n}");
                let statuses: Vec<Value> = st
                    .prs
                    .iter()
                    .find(|((r, _), p)| *r == repo && p.head == *sha)
                    .map(|(_, p)| p.statuses.clone())
                    .unwrap_or_default();
                ok(json!({"state": "pending", "sha": sha, "statuses": statuses}))
            }
            _ => unexpected(&mut *st),
        }
    }
}

#[derive(Clone, Default)]
struct Fake {
    state: Arc<Mutex<State>>,
}

impl Fake {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn add_pr(&self, repo: &str, number: u64, head: &str, author: &str) {
        self.lock().prs.insert(
            (repo.to_string(), number),
            FakePr {
                state: "open".into(),
                merged: false,
                head: head.to_string(),
                author: author.to_string(),
                reviews: vec![],
                check_runs: green_runs(),
                statuses: green_statuses(),
                reviews_status: None,
            },
        );
    }

    fn edit(&self, repo: &str, number: u64, f: impl FnOnce(&mut FakePr)) {
        f(self
            .lock()
            .prs
            .get_mut(&(repo.to_string(), number))
            .expect("a fake PR"));
    }

    fn add_review(
        &self,
        repo: &str,
        number: u64,
        login: &str,
        commit: &str,
        at: DateTime<Utc>,
        state: &str,
    ) {
        self.edit(repo, number, |p| {
            let id = 100 + p.reviews.len() as u64;
            p.reviews.push(json!({
                "id": id,
                "user": {"login": login},
                "commit_id": commit,
                "submitted_at": github_time(at),
                "state": state,
                "body": "",
            }));
        });
    }

    fn script_posts(&self, replies: Vec<PostReply>) {
        self.lock().post_replies.extend(replies);
    }

    fn requests(&self) -> Vec<Rec> {
        self.lock().requests.clone()
    }

    fn count(&self) -> usize {
        self.lock().requests.len()
    }

    fn posts(&self) -> Vec<Rec> {
        self.requests()
            .into_iter()
            .filter(|r| r.method == "POST")
            .collect()
    }

    fn created(&self) -> Vec<u64> {
        self.lock().created.clone()
    }

    /// Every request went to a route the engine may use, with its User-Agent
    /// and the token, and nothing else was asked of GitHub.
    fn verify(&self) {
        let st = self.lock();
        assert!(
            st.unexpected.is_empty(),
            "requests to routes the engine must never use: {:?}",
            st.unexpected
        );
        let auth = format!("Bearer {CRED}");
        for r in &st.requests {
            assert!(
                r.method == "GET" || r.method == "POST",
                "only GET and POST: {} {}",
                r.method,
                r.path
            );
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
            assert_eq!(
                r.ua.as_deref(),
                Some(UA),
                "User-Agent on {} {}",
                r.method,
                r.path
            );
            assert_eq!(
                r.auth.as_deref(),
                Some(auth.as_str()),
                "the token on {}",
                r.path
            );
            assert_ne!(r.host, "api.github.com");
        }
    }
}

/// The auto gate: scripted answers, then `otherwise`. Records the grant and
/// how many requests the fake had seen at each call.
struct ScriptGate {
    fake: Fake,
    script: Mutex<VecDeque<bool>>,
    otherwise: bool,
    calls: Mutex<Vec<(String, usize)>>,
}

impl ScriptGate {
    fn calls(&self) -> Vec<(String, usize)> {
        self.calls.lock().unwrap().clone()
    }
}

impl AutoGate for ScriptGate {
    fn still_armed(&self, grant_id: &str) -> bool {
        let at = self.fake.count();
        self.calls.lock().unwrap().push((grant_id.to_string(), at));
        self.script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(self.otherwise)
    }
}

fn make_engine(
    store: &Arc<DecisionStore>,
    api_base: String,
    perri_dir: PathBuf,
    gate: Arc<dyn AutoGate>,
) -> Arc<Engine> {
    let token: TokenSource = Arc::new(|| Some(CRED.to_string()));
    let mut cfg = EngineConfig::new(api_base, token, Some(perri_dir));
    cfg.gate = gate;
    cfg.reconcile_retry = Duration::from_millis(50);
    cfg.reconcile_attempts = 3;
    Engine::new(Arc::clone(store), cfg)
}

struct Rig {
    _server: MockServer,
    uri: String,
    fake: Fake,
    dir: tempfile::TempDir,
    gate: Arc<ScriptGate>,
    store: Arc<DecisionStore>,
    engine: Arc<Engine>,
}

impl Rig {
    /// Production's gate: never armed.
    async fn new() -> Rig {
        Rig::with_gate(vec![], false).await
    }

    /// Auto mode armed for every call.
    async fn armed() -> Rig {
        Rig::with_gate(vec![], true).await
    }

    async fn with_gate(script: Vec<bool>, otherwise: bool) -> Rig {
        let server = MockServer::start().await;
        let fake = Fake::default();
        Mock::given(any())
            .respond_with(GithubResponder(Arc::clone(&fake.state)))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let gate = Arc::new(ScriptGate {
            fake: fake.clone(),
            script: Mutex::new(script.into()),
            otherwise,
            calls: Mutex::new(vec![]),
        });
        let store = Arc::new(DecisionStore::open(&dir.path().join("state"), HOST));
        let uri = server.uri();
        let engine = make_engine(&store, uri.clone(), dir.path().join("perri"), gate.clone());
        Rig {
            _server: server,
            uri,
            fake,
            dir,
            gate,
            store,
            engine,
        }
    }

    fn state_dir(&self) -> PathBuf {
        self.dir.path().join("state")
    }

    fn perri_dir(&self) -> PathBuf {
        self.dir.path().join("perri")
    }

    /// The daemon restarts: the store is read back from disk, a new engine.
    fn restart(&mut self) {
        self.store = Arc::new(DecisionStore::open(&self.state_dir(), HOST));
        self.engine = make_engine(
            &self.store,
            self.uri.clone(),
            self.perri_dir(),
            self.gate.clone(),
        );
    }

    fn propose(&self, n: NewDecision) -> PerriDecision {
        self.store.propose(n).expect("propose")
    }

    fn get(&self, id: &str) -> PerriDecision {
        self.store.get(id).expect("the decision")
    }

    async fn settle(&self) {
        tokio::time::timeout(Duration::from_secs(30), self.engine.idle())
            .await
            .expect("the engine went idle");
    }

    /// The approval signal lines Perri's queue reads.
    fn approvals(&self) -> Vec<Value> {
        match std::fs::read_to_string(self.perri_dir().join("approvals.jsonl")) {
            Ok(text) => text
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| serde_json::from_str(l).expect("an approval line is JSON"))
                .collect(),
            Err(_) => vec![],
        }
    }

    fn queue_dirty(&self) -> bool {
        self.perri_dir().join("queue.dirty").exists()
    }
}

fn drain(rx: &mut tokio::sync::broadcast::Receiver<PostEvent>) -> Vec<PostEvent> {
    let mut out = vec![];
    while let Ok(e) = rx.try_recv() {
        out.push(e);
    }
    out
}

fn position(reqs: &[Rec], method: &str, path: &str) -> usize {
    reqs.iter()
        .position(|r| r.method == method && r.path == path)
        .unwrap_or_else(|| {
            panic!(
                "no {method} {path} in {:?}",
                reqs.iter().map(|r| &r.path).collect::<Vec<_>>()
            )
        })
}

// ── decisions ─────────────────────────────────────────────────────────────────

fn head(c: char) -> String {
    std::iter::repeat(c).take(40).collect()
}

fn pr(number: u64, head_sha: &str) -> DecisionPr {
    DecisionPr {
        repo: REPO.to_string(),
        number,
        head_sha: head_sha.to_string(),
        title: format!("Fix the thing #{number}"),
        author: "alice".to_string(),
        changed_lines: Some(12),
        ci: CiState::Success,
        protected: false,
    }
}

fn approve_draft() -> ReviewDraft {
    ReviewDraft {
        event: ReviewEvent::Approve,
        body: "Looks good — two nits.".into(),
        comments: vec![
            InlineComment {
                path: "src/lib.rs".into(),
                line: 12,
                side: Side::Right,
                body: "Prefer `?` here.".into(),
            },
            InlineComment {
                path: "docs/café.md".into(),
                line: 3,
                side: Side::Left,
                body: "Typo: «recieve» → «receive».".into(),
            },
        ],
    }
}

fn rc_draft() -> ReviewDraft {
    ReviewDraft {
        event: ReviewEvent::RequestChanges,
        body: "Please add a test for the empty list.\nIt panics today.".into(),
        comments: vec![InlineComment {
            path: "src/queue.rs".into(),
            line: 40,
            side: Side::Right,
            body: "This unwraps None.".into(),
        }],
    }
}

fn single(rec: Recommendation, draft: Option<ReviewDraft>, p: DecisionPr) -> NewDecision {
    NewDecision {
        run_id: Some("run-1".into()),
        kind: DecisionKind::Single,
        prs: vec![p],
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

fn approve(p: DecisionPr) -> NewDecision {
    single(Recommendation::Approve, Some(approve_draft()), p)
}

fn request_changes(p: DecisionPr) -> NewDecision {
    single(Recommendation::RequestChanges, Some(rc_draft()), p)
}

fn batch(prs: Vec<DecisionPr>) -> NewDecision {
    NewDecision {
        run_id: Some("run-1".into()),
        kind: DecisionKind::Batch,
        prs,
        recommendation: Recommendation::Approve,
        confidence: Confidence::High,
        checks_incomplete: false,
        denied_commands: 0,
        draft_secret: false,
        counts: FindingCounts::default(),
        reasoning: "Dependency bumps, CI green.".into(),
        reasoning_redacted: false,
        draft: None,
        batch_label: Some(BatchLabel::DependencyBumps),
    }
}

fn auto_by() -> AnsweredBy {
    AnsweredBy {
        kind: AnsweredByKind::Auto,
        name: HOST.into(),
    }
}

fn reason(d: &PerriDecision) -> Option<NotPosted> {
    d.outcome.as_ref().and_then(|o| o.reason)
}

/// The decision went back to `open`, answerable again under a new offer.
fn assert_reoffered(before: &PerriDecision, after: &PerriDecision) {
    assert_eq!(after.state, DecisionState::Open, "back to open");
    assert_ne!(after.nonce, before.nonce, "a re-offer has a new nonce");
    assert!(
        after.offered_at_ms > before.offered_at_ms,
        "a re-offer is stamped strictly later ({} > {})",
        after.offered_at_ms,
        before.offered_at_ms
    );
    assert_eq!(after.answered, None, "the answer is cleared");
}

// ── 1-3: what each answer posts ───────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn approving_an_approve_draft_posts_exactly_the_draft_once_and_signals_the_queue() {
    let rig = Rig::new().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    let d = rig.propose(approve(pr(7, &h)));
    rig.fake.lock().snapshot_file = Some(rig.state_dir().join("perri-decisions.json"));
    let mut events = rig.store.subscribe_events();

    assert_eq!(
        rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME)),
        AnswerResult::Accepted
    );
    rig.settle().await;

    // The answer was on disk before GitHub heard anything.
    let snapshot = rig
        .fake
        .lock()
        .snapshot
        .clone()
        .flatten()
        .expect("the file existed");
    let file: Value = serde_json::from_slice(&snapshot).unwrap();
    let rec = file["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == json!(d.id))
        .unwrap()
        .clone();
    assert_eq!(
        rec["state"],
        json!("posting"),
        "posting was written before any request"
    );
    assert_eq!(rec["answered"]["answer"], json!("approve"));

    let posts = rig.fake.posts();
    assert_eq!(posts.len(), 1, "exactly one POST");
    assert_eq!(posts[0].path, "/repos/acme/web/pulls/7/reviews");
    let review = review_for(&d, Answer::Approve).unwrap();
    let want = post_body(&review, &h);
    assert_eq!(
        posts[0].body,
        serde_json::to_vec(&want).unwrap(),
        "byte for byte"
    );
    assert_eq!(
        posts[0].json(),
        json!({
            "commit_id": h,
            "event": "APPROVE",
            "body": "Looks good — two nits.",
            "comments": [
                {"path": "src/lib.rs", "line": 12, "side": "RIGHT", "body": "Prefer `?` here."},
                {"path": "docs/café.md", "line": 3, "side": "LEFT", "body": "Typo: «recieve» → «receive»."},
            ],
        })
    );

    // Checked before posting: the PR, then the reviews, then the POST.
    let reqs = rig.fake.requests();
    let pull = position(&reqs, "GET", "/repos/acme/web/pulls/7");
    let reviews = position(&reqs, "GET", "/repos/acme/web/pulls/7/reviews");
    let post = position(&reqs, "POST", "/repos/acme/web/pulls/7/reviews");
    assert!(
        pull < post && reviews < post,
        "the PR and its reviews are read before the POST"
    );

    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::Posted);
    let outcome = after.outcome.as_ref().unwrap();
    assert_eq!(outcome.review_ids, rig.fake.created());
    assert_eq!(outcome.posted_digests, vec![review_digest(&review)]);
    assert_eq!(after.answered.as_ref().unwrap().by, mac(MAC_NAME));
    assert!(after.ended_at.is_some());

    let approvals = rig.approvals();
    assert_eq!(approvals.len(), 1, "one approval signal line");
    assert_eq!(approvals[0]["repo"], json!(REPO));
    assert_eq!(approvals[0]["number"], json!(7));
    assert_eq!(approvals[0]["head_sha"], json!(h));
    assert!(rig.queue_dirty(), "queue.dirty touched");

    let evs = drain(&mut events);
    assert_eq!(evs.len(), 1, "one PostEvent per outcome");
    assert_eq!(evs[0].decision_id, d.id);
    assert_eq!(evs[0].trigger, PostEventTrigger::Answer);
    assert_eq!(evs[0].grant_id, None);
    assert_eq!(
        evs[0].per_pr,
        vec![PostEventPr {
            repo: REPO.into(),
            number: 7,
            head: h.clone(),
            event: ReviewEvent::Approve,
            result: PrResult::Posted,
            review_id: Some(outcome.review_ids[0]),
            digest: Some(review_digest(&review)),
        }]
    );
    let ev_json = serde_json::to_string(&evs[0]).unwrap();
    for text in [
        "Looks good",
        "src/lib.rs",
        "Prefer",
        "Fix the thing",
        "alice",
    ] {
        assert!(
            !ev_json.contains(text),
            "the PostEvent carries no body, path, title or author: {text}"
        );
    }
    rig.fake.verify();
}

#[tokio::test(flavor = "multi_thread")]
async fn approving_a_request_changes_decision_posts_a_bare_approval() {
    let rig = Rig::new().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    let d = rig.propose(request_changes(pr(7, &h)));

    assert_eq!(
        rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME)),
        AnswerResult::Accepted
    );
    rig.settle().await;

    let posts = rig.fake.posts();
    assert_eq!(posts.len(), 1);
    let body = posts[0].json();
    assert_eq!(
        body,
        json!({"commit_id": h, "event": "APPROVE", "body": ""})
    );
    assert!(
        body.get("comments").is_none(),
        "a bare approval sends no comments key"
    );
    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::Posted);
    assert_eq!(
        after.outcome.unwrap().posted_digests,
        vec![review_digest(&PostedReview::bare_approval())]
    );
    assert_eq!(rig.approvals().len(), 1);
    rig.fake.verify();
}

#[tokio::test(flavor = "multi_thread")]
async fn requesting_changes_posts_the_draft_and_writes_no_approval_signal() {
    let rig = Rig::new().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    let d = rig.propose(request_changes(pr(7, &h)));

    assert_eq!(
        rig.engine
            .answer(&d.id, Answer::RequestChanges, mac(MAC_NAME)),
        AnswerResult::Accepted
    );
    rig.settle().await;

    let posts = rig.fake.posts();
    assert_eq!(posts.len(), 1);
    let review = review_for(&d, Answer::RequestChanges).unwrap();
    assert_eq!(
        posts[0].body,
        serde_json::to_vec(&post_body(&review, &h)).unwrap()
    );
    assert_eq!(
        posts[0].json(),
        json!({
            "commit_id": h,
            "event": "REQUEST_CHANGES",
            "body": "Please add a test for the empty list.\nIt panics today.",
            "comments": [{"path": "src/queue.rs", "line": 40, "side": "RIGHT", "body": "This unwraps None."}],
        })
    );
    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::Posted);
    assert_eq!(
        after.outcome.unwrap().posted_digests,
        vec![review_digest(&review)]
    );
    assert!(
        rig.approvals().is_empty(),
        "no approval signal for request changes"
    );
    assert!(!rig.queue_dirty());
    rig.fake.verify();
}

// ── 4: leave ──────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn leave_posts_nothing_and_a_left_decision_stays_answerable_at_the_mac_only() {
    let rig = Rig::new().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    let d = rig.propose(approve(pr(7, &h)));

    assert_eq!(
        rig.engine.answer(&d.id, Answer::Leave, mac(MAC_NAME)),
        AnswerResult::Accepted
    );
    rig.settle().await;
    assert_eq!(rig.fake.count(), 0, "leave sends nothing to GitHub");
    assert_eq!(rig.get(&d.id).state, DecisionState::Left);

    let phone = AnsweredBy {
        kind: AnsweredByKind::Device,
        name: "Rivera's iPhone".into(),
    };
    assert_eq!(
        rig.engine.answer(&d.id, Answer::Approve, phone),
        AnswerResult::NotOpen
    );
    assert_eq!(
        rig.engine.answer(&d.id, Answer::Leave, mac(MAC_NAME)),
        AnswerResult::NotOffered,
        "a left decision does not offer leave again"
    );
    assert_eq!(
        rig.engine.answer_auto(&d.id, GRANT),
        AutoAnswerResult::NotOpen,
        "never auto-posted"
    );
    rig.settle().await;
    assert_eq!(rig.fake.count(), 0);

    assert_eq!(
        rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME)),
        AnswerResult::Accepted
    );
    rig.settle().await;
    assert_eq!(rig.fake.posts().len(), 1);
    assert_eq!(rig.get(&d.id).state, DecisionState::Posted);
    rig.fake.verify();
}

// ── 5-7: what the live read refuses ──────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn a_head_that_moved_on_github_is_not_posted() {
    let rig = Rig::new().await;
    rig.fake.add_pr(REPO, 7, &head('b'), "alice");
    let d = rig.propose(approve(pr(7, &head('a'))));

    rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
    rig.settle().await;

    assert!(rig.fake.posts().is_empty());
    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::NotPosted);
    assert_eq!(reason(&after), Some(NotPosted::HeadMoved));
    assert!(rig.approvals().is_empty());
    // Terminal: answering again posts nothing.
    assert!(matches!(
        rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME)),
        AnswerResult::AnsweredElsewhere { .. }
    ));
    rig.settle().await;
    assert!(rig.fake.posts().is_empty());
    rig.fake.verify();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_closed_or_merged_pr_is_not_posted() {
    for (state, merged) in [("closed", false), ("closed", true)] {
        let rig = Rig::new().await;
        let h = head('a');
        rig.fake.add_pr(REPO, 7, &h, "alice");
        rig.fake.edit(REPO, 7, |p| {
            p.state = state.into();
            p.merged = merged;
        });
        let d = rig.propose(approve(pr(7, &h)));
        rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
        rig.settle().await;
        assert!(rig.fake.posts().is_empty(), "{state} merged={merged}");
        let after = rig.get(&d.id);
        assert_eq!(after.state, DecisionState::NotPosted);
        assert_eq!(
            reason(&after),
            Some(NotPosted::PrClosed),
            "{state} merged={merged}"
        );
        rig.fake.verify();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_operators_own_pr_is_never_posted() {
    let rig = Rig::new().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, ME);
    let d = rig.propose(approve(pr(7, &h)));
    rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
    rig.settle().await;
    assert!(rig.fake.posts().is_empty());
    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::NotPosted);
    assert_eq!(reason(&after), Some(NotPosted::OwnPr));
    rig.fake.verify();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_own_review_on_the_head_since_the_decision_ends_it_answered_on_github() {
    let rig = Rig::new().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    let d = rig.propose(approve(pr(7, &h)));
    rig.fake.add_review(
        REPO,
        7,
        ME,
        &h,
        d.created_at + chrono::Duration::seconds(2),
        "APPROVED",
    );
    let mut events = rig.store.subscribe_events();

    rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
    rig.settle().await;

    assert!(rig.fake.posts().is_empty(), "no POST over an own review");
    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::AnsweredOnGithub);
    let by = after.answered.as_ref().unwrap();
    assert_eq!(by.by.kind, AnsweredByKind::Github);
    assert_eq!(by.answer, Answer::Approve, "the answer GitHub shows");
    assert!(rig.approvals().is_empty());
    let evs = drain(&mut events);
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0].per_pr[0].result, PrResult::AnsweredOnGithub);
    assert_eq!(evs[0].per_pr[0].review_id, None);
    rig.fake.verify();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_review_before_the_decision_or_by_someone_else_or_on_another_head_does_not_count() {
    let rig = Rig::new().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    let d = rig.propose(approve(pr(7, &h)));
    let later = d.created_at + chrono::Duration::seconds(2);
    rig.fake.add_review(
        REPO,
        7,
        ME,
        &h,
        d.created_at - chrono::Duration::seconds(120),
        "APPROVED",
    );
    rig.fake.add_review(REPO, 7, "bob", &h, later, "APPROVED");
    rig.fake
        .add_review(REPO, 7, ME, &head('0'), later, "APPROVED");

    rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
    rig.settle().await;

    assert_eq!(rig.fake.posts().len(), 1);
    assert_eq!(rig.get(&d.id).state, DecisionState::Posted);
    rig.fake.verify();
}

// ── 8-9: what GitHub's answer to the POST means ──────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn a_422_on_a_draft_with_comments_is_anchor_gone_and_never_retried_as_body_only() {
    let rig = Rig::new().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    rig.fake.script_posts(vec![PostReply::Status(422, vec![])]);
    let d = rig.propose(approve(pr(7, &h)));

    rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
    rig.settle().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    rig.settle().await;

    let posts = rig.fake.posts();
    assert_eq!(
        posts.len(),
        1,
        "exactly one POST: never a second body-only POST"
    );
    assert!(posts[0].json().get("comments").is_some());
    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::NotPosted);
    assert_eq!(reason(&after), Some(NotPosted::AnchorGone));
    assert!(rig.approvals().is_empty());
    rig.fake.verify();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_422_on_a_bare_approval_is_github_refused() {
    let rig = Rig::new().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    rig.fake.script_posts(vec![PostReply::Status(422, vec![])]);
    let d = rig.propose(request_changes(pr(7, &h)));
    rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
    rig.settle().await;
    assert_eq!(rig.fake.posts().len(), 1);
    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::NotPosted);
    assert_eq!(reason(&after), Some(NotPosted::GithubRefused));
    rig.fake.verify();
}

#[tokio::test(flavor = "multi_thread")]
async fn each_post_status_maps_to_its_outcome() {
    let cases: Vec<(PostReply, NotPosted, DecisionState)> = vec![
        (
            PostReply::Status(401, vec![]),
            NotPosted::GithubRefused,
            DecisionState::NotPosted,
        ),
        (
            PostReply::Status(403, vec![]),
            NotPosted::GithubRefused,
            DecisionState::NotPosted,
        ),
        (
            PostReply::Status(403, vec![("x-ratelimit-remaining", "0")]),
            NotPosted::RateLimited,
            DecisionState::Open,
        ),
        (
            PostReply::Status(429, vec![("retry-after", "30")]),
            NotPosted::RateLimited,
            DecisionState::Open,
        ),
        (
            PostReply::Status(500, vec![]),
            NotPosted::GithubUnreachable,
            DecisionState::Open,
        ),
        (
            PostReply::Status(502, vec![]),
            NotPosted::GithubUnreachable,
            DecisionState::Open,
        ),
    ];
    for (reply, want_reason, want_state) in cases {
        let rig = Rig::new().await;
        let h = head('a');
        rig.fake.add_pr(REPO, 7, &h, "alice");
        rig.fake.script_posts(vec![reply.clone()]);
        let d = rig.propose(approve(pr(7, &h)));
        rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
        rig.settle().await;
        assert_eq!(rig.fake.posts().len(), 1, "{reply:?}");
        let after = rig.get(&d.id);
        assert_eq!(reason(&after), Some(want_reason), "{reply:?}");
        assert_eq!(after.state, want_state, "{reply:?}");
        if want_state == DecisionState::Open {
            assert_reoffered(&d, &after);
        }
        assert!(
            rig.approvals().is_empty(),
            "{reply:?}: nothing posted, no signal"
        );
        rig.fake.verify();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_5xx_reoffers_the_decision_and_the_next_answer_posts() {
    let rig = Rig::new().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    rig.fake.script_posts(vec![PostReply::Status(500, vec![])]);
    let d = rig.propose(approve(pr(7, &h)));

    rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
    rig.settle().await;
    let reoffered = rig.get(&d.id);
    assert_reoffered(&d, &reoffered);
    assert_eq!(
        reason(&reoffered),
        Some(NotPosted::GithubUnreachable),
        "the reason is kept"
    );

    assert_eq!(
        rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME)),
        AnswerResult::Accepted
    );
    rig.settle().await;
    assert_eq!(rig.fake.posts().len(), 2);
    assert_eq!(rig.get(&d.id).state, DecisionState::Posted);
    rig.fake.verify();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_github_reoffers_the_decision() {
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(DecisionStore::in_memory(HOST));
    let engine = make_engine(
        &store,
        format!("http://127.0.0.1:{port}"),
        dir.path().join("perri"),
        Arc::new(NeverArmed),
    );
    let d = store.propose(approve(pr(7, &head('a')))).unwrap();
    assert_eq!(
        engine.answer(&d.id, Answer::Approve, mac(MAC_NAME)),
        AnswerResult::Accepted
    );
    tokio::time::timeout(Duration::from_secs(30), engine.idle())
        .await
        .unwrap();
    let after = store.get(&d.id).unwrap();
    assert_reoffered(&d, &after);
    assert_eq!(reason(&after), Some(NotPosted::GithubUnreachable));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rate_limit_reoffers_and_no_request_goes_out_before_retry_after_passes() {
    let rig = Rig::new().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    rig.fake
        .script_posts(vec![PostReply::Status(429, vec![("retry-after", "1")])]);
    let d = rig.propose(approve(pr(7, &h)));

    rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
    rig.settle().await;
    let first = rig.get(&d.id);
    assert_reoffered(&d, &first);
    assert_eq!(reason(&first), Some(NotPosted::RateLimited));
    let seen = rig.fake.count();

    // Answered again at once: nothing goes to GitHub, the decision is re-offered.
    assert_eq!(
        rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME)),
        AnswerResult::Accepted
    );
    rig.settle().await;
    assert_eq!(
        rig.fake.count(),
        seen,
        "no request before Retry-After passes"
    );
    let second = rig.get(&d.id);
    assert_reoffered(&first, &second);
    assert_eq!(reason(&second), Some(NotPosted::RateLimited));

    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(
        rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME)),
        AnswerResult::Accepted
    );
    rig.settle().await;
    assert_eq!(rig.fake.posts().len(), 2);
    assert_eq!(rig.get(&d.id).state, DecisionState::Posted);
    rig.fake.verify();
}

// ── 10, 23: a lost outcome is reconciled, never re-posted ─────────────────────

/// Post with the daemon "dying" right after the POST, then restart and
/// reconcile.
async fn lost_outcome(
    auto: bool,
    reply: PostReply,
    reviews_status: Option<u16>,
) -> (Rig, PerriDecision) {
    let mut rig = if auto {
        Rig::armed().await
    } else {
        Rig::new().await
    };
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    rig.fake.script_posts(vec![reply]);
    let d = rig.propose(approve(pr(7, &h)));
    rig.engine.inject_crash_after_post();
    if auto {
        assert_eq!(
            rig.engine.answer_auto(&d.id, GRANT),
            AutoAnswerResult::Accepted(Answer::Approve)
        );
    } else {
        assert_eq!(
            rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME)),
            AnswerResult::Accepted
        );
    }
    rig.settle().await;
    assert_eq!(rig.fake.posts().len(), 1);
    assert_eq!(
        rig.get(&d.id).state,
        DecisionState::Posting,
        "the outcome was lost"
    );

    if let Some(s) = reviews_status {
        rig.fake.edit(REPO, 7, |p| p.reviews_status = Some(s));
    }
    rig.restart();
    rig.engine.reconcile_on_start(Duration::from_secs(5)).await;
    (rig, d)
}

async fn assert_reconciled_as_posted(auto: bool) {
    let (rig, d) = lost_outcome(auto, PostReply::Created, None).await;
    rig.settle().await;
    let after = rig.get(&d.id);
    assert_eq!(
        after.state,
        DecisionState::Posted,
        "the own review on GitHub proves it posted"
    );
    let outcome = after.outcome.unwrap();
    assert_eq!(
        outcome.review_ids,
        rig.fake.created(),
        "the review's id is recorded"
    );
    assert_eq!(
        outcome.posted_digests,
        vec![review_digest(&review_for(&d, Answer::Approve).unwrap())]
    );
    assert_eq!(rig.fake.posts().len(), 1, "exactly one POST in total");
    rig.fake.verify();
}

async fn assert_reconciled_as_outcome_unknown(auto: bool) {
    let (rig, d) = lost_outcome(auto, PostReply::CreatedSilently, None).await;
    rig.settle().await;
    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::NotPosted);
    assert_eq!(reason(&after), Some(NotPosted::OutcomeUnknown));
    // Terminal: never re-posted, whoever answers.
    assert!(matches!(
        rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME)),
        AnswerResult::AnsweredElsewhere { .. }
    ));
    assert!(!matches!(
        rig.engine.answer_auto(&d.id, GRANT),
        AutoAnswerResult::Accepted(_)
    ));
    assert!(!rig.engine.start_posting(&d.id, PostTrigger::Answer));
    rig.settle().await;
    assert_eq!(
        rig.fake.posts().len(),
        1,
        "one POST in total, none after reconcile"
    );
    rig.fake.verify();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_outcome_is_reconciled_as_posted_from_the_own_review_without_reposting() {
    assert_reconciled_as_posted(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_outcome_with_no_review_on_github_ends_outcome_unknown_and_is_never_reposted() {
    assert_reconciled_as_outcome_unknown(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_auto_outcome_is_reconciled_as_posted_without_reposting() {
    assert_reconciled_as_posted(true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_auto_outcome_with_no_review_ends_outcome_unknown_and_is_never_reposted() {
    assert_reconciled_as_outcome_unknown(true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_outcome_github_cannot_answer_for_stays_posting_then_ends_outcome_unknown() {
    let (rig, d) = lost_outcome(false, PostReply::Created, Some(500)).await;
    let reviews_path = "/repos/acme/web/pulls/7/reviews";
    let reads_at_restart = rig
        .fake
        .requests()
        .iter()
        .filter(|r| r.method == "GET" && r.path == reviews_path)
        .count();
    assert_eq!(
        rig.get(&d.id).state,
        DecisionState::Posting,
        "unreadable: still posting after the first pass"
    );
    rig.settle().await;
    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::NotPosted);
    assert_eq!(reason(&after), Some(NotPosted::OutcomeUnknown));
    let reads = rig
        .fake
        .requests()
        .iter()
        .filter(|r| r.method == "GET" && r.path == reviews_path)
        .count();
    // One read before the crash; then at most `reconcile_attempts` (3).
    assert!(
        reads > reads_at_restart,
        "it kept reading in the background"
    );
    assert!(reads <= 1 + 3, "at most reconcile_attempts reads: {reads}");
    assert_eq!(rig.fake.posts().len(), 1, "never re-posted");
    rig.fake.verify();
}

// ── 11, 20: first answer wins ─────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sixteen_racing_mac_answers_post_once_and_the_losers_learn_who_won() {
    let rig = Rig::new().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    let d = rig.propose(request_changes(pr(7, &h)));
    let barrier = Arc::new(tokio::sync::Barrier::new(16));
    let mut tasks = vec![];
    for i in 0..16 {
        let engine = Arc::clone(&rig.engine);
        let barrier = Arc::clone(&barrier);
        let id = d.id.clone();
        tasks.push(tokio::spawn(async move {
            let answer = if i % 2 == 0 {
                Answer::Approve
            } else {
                Answer::RequestChanges
            };
            barrier.wait().await;
            engine.answer(&id, answer, mac(&format!("mac-{i}")))
        }));
    }
    let mut results = vec![];
    for t in tasks {
        results.push(t.await.unwrap());
    }
    rig.settle().await;

    let winners = results
        .iter()
        .filter(|r| **r == AnswerResult::Accepted)
        .count();
    assert_eq!(winners, 1, "exactly one answer wins: {results:?}");
    let won = rig.get(&d.id).answered.unwrap();
    for r in results.iter().filter(|r| **r != AnswerResult::Accepted) {
        assert_eq!(
            r,
            &AnswerResult::AnsweredElsewhere {
                by: won.by.clone(),
                answer: won.answer
            },
            "a loser is told who won and with what"
        );
    }
    let posts = rig.fake.posts();
    assert_eq!(posts.len(), 1, "exactly one POST");
    let want_event = if won.answer == Answer::Approve {
        "APPROVE"
    } else {
        "REQUEST_CHANGES"
    };
    assert_eq!(
        posts[0].json()["event"],
        json!(want_event),
        "the winner's review was posted"
    );
    rig.fake.verify();
}

#[derive(Debug)]
enum Got {
    Mac(AnswerResult),
    Auto(AutoAnswerResult),
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auto_and_a_mac_answer_racing_post_once_and_the_loser_learns_who_won() {
    let rig = Rig::armed().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    let d = rig.propose(approve(pr(7, &h)));
    let barrier = Arc::new(tokio::sync::Barrier::new(16));
    let mut tasks = vec![];
    for i in 0..16 {
        let engine = Arc::clone(&rig.engine);
        let barrier = Arc::clone(&barrier);
        let id = d.id.clone();
        tasks.push(tokio::spawn(async move {
            barrier.wait().await;
            if i % 2 == 0 {
                Got::Auto(engine.answer_auto(&id, GRANT))
            } else {
                Got::Mac(engine.answer(&id, Answer::Approve, mac(MAC_NAME)))
            }
        }));
    }
    let mut results = vec![];
    for t in tasks {
        results.push(t.await.unwrap());
    }
    rig.settle().await;

    let won = rig.get(&d.id).answered.unwrap();
    let mut winners = 0;
    for r in &results {
        match r {
            Got::Mac(AnswerResult::Accepted) | Got::Auto(AutoAnswerResult::Accepted(_)) => {
                winners += 1
            }
            Got::Mac(AnswerResult::AnsweredElsewhere { by, answer })
            | Got::Auto(AutoAnswerResult::AnsweredElsewhere { by, answer }) => {
                assert_eq!(by, &won.by, "the loser is told who won");
                assert_eq!(*answer, won.answer);
            }
            other => panic!("unexpected result {other:?}"),
        }
    }
    assert_eq!(winners, 1, "exactly one answer wins: {results:?}");
    assert!(won.by == auto_by() || won.by == mac(MAC_NAME));
    assert_eq!(rig.fake.posts().len(), 1, "exactly one POST");
    rig.fake.verify();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_posting_task_is_refused_and_the_trigger_must_match_the_answer() {
    let rig = Rig::armed().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    let d = rig.propose(approve(pr(7, &h)));
    assert!(
        !rig.engine.start_posting(&d.id, PostTrigger::Answer),
        "an open decision is not posted"
    );
    assert_eq!(rig.fake.count(), 0);

    rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
    assert!(
        !rig.engine.start_posting(&d.id, PostTrigger::Answer),
        "one task per decision"
    );
    assert!(
        !rig.engine.start_posting(
            &d.id,
            PostTrigger::Auto {
                grant_id: GRANT.into()
            }
        ),
        "a Mac answer is never posted as auto"
    );
    rig.settle().await;
    assert!(
        !rig.engine.start_posting(&d.id, PostTrigger::Answer),
        "a posted decision is done"
    );
    rig.settle().await;
    assert_eq!(rig.fake.posts().len(), 1);
    assert!(
        rig.gate.calls().is_empty(),
        "a Mac answer never asks the auto gate"
    );
    rig.fake.verify();
}

// ── 12: batches ───────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_posts_a_bare_approval_to_every_member() {
    let rig = Rig::new().await;
    let heads = [head('a'), head('b'), head('c')];
    for (i, h) in heads.iter().enumerate() {
        rig.fake.add_pr(REPO, i as u64 + 1, h, "dependabot[bot]");
    }
    let d = rig.propose(batch(
        heads
            .iter()
            .enumerate()
            .map(|(i, h)| pr(i as u64 + 1, h))
            .collect(),
    ));
    rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
    rig.settle().await;

    let posts = rig.fake.posts();
    assert_eq!(posts.len(), 3);
    for (i, h) in heads.iter().enumerate() {
        assert_eq!(
            posts[i].path,
            format!("/repos/acme/web/pulls/{}/reviews", i + 1)
        );
        assert_eq!(
            posts[i].json(),
            json!({"commit_id": h, "event": "APPROVE", "body": ""})
        );
    }
    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::Posted);
    let o = after.outcome.unwrap();
    assert_eq!(
        o.per_pr,
        vec![
            (1, PrResult::Posted),
            (2, PrResult::Posted),
            (3, PrResult::Posted)
        ]
    );
    assert_eq!(o.review_ids, rig.fake.created());
    assert_eq!(
        o.posted_digests,
        vec![review_digest(&PostedReview::bare_approval()); 3]
    );
    assert_eq!(rig.approvals().len(), 3);
    rig.fake.verify();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_member_whose_head_moved_is_skipped_and_the_others_still_post() {
    let rig = Rig::new().await;
    rig.fake.add_pr(REPO, 1, &head('a'), "dependabot[bot]");
    rig.fake.add_pr(REPO, 2, &head('d'), "dependabot[bot]"); // moved from b
    rig.fake.add_pr(REPO, 3, &head('c'), "dependabot[bot]");
    let d = rig.propose(batch(vec![
        pr(1, &head('a')),
        pr(2, &head('b')),
        pr(3, &head('c')),
    ]));
    let mut events = rig.store.subscribe_events();

    rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
    rig.settle().await;

    let posts = rig.fake.posts();
    let paths: Vec<&str> = posts.iter().map(|p| p.path.as_str()).collect();
    assert_eq!(
        paths,
        vec![
            "/repos/acme/web/pulls/1/reviews",
            "/repos/acme/web/pulls/3/reviews"
        ]
    );
    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::NotPosted);
    let o = after.outcome.clone().unwrap();
    assert_eq!(o.reason, Some(NotPosted::HeadMoved));
    assert_eq!(
        o.per_pr,
        vec![
            (1, PrResult::Posted),
            (2, PrResult::HeadMoved),
            (3, PrResult::Posted)
        ]
    );
    assert_eq!(o.review_ids.len(), 2, "members already posted stay posted");
    assert_eq!(o.review_ids, rig.fake.created());
    assert_eq!(
        o.posted_digests,
        vec![review_digest(&PostedReview::bare_approval()); 2]
    );
    let numbers: Vec<Value> = rig
        .approvals()
        .iter()
        .map(|a| a["number"].clone())
        .collect();
    assert_eq!(numbers, vec![json!(1), json!(3)]);

    let evs = drain(&mut events);
    assert_eq!(evs.len(), 1);
    let results: Vec<PrResult> = evs[0].per_pr.iter().map(|p| p.result).collect();
    assert_eq!(
        results,
        vec![PrResult::Posted, PrResult::HeadMoved, PrResult::Posted]
    );
    assert_eq!(evs[0].per_pr[1].review_id, None);
    assert_eq!(evs[0].per_pr[1].head, head('b'));

    // Failed members are not retried.
    assert!(matches!(
        rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME)),
        AnswerResult::AnsweredElsewhere { .. }
    ));
    rig.settle().await;
    assert_eq!(rig.fake.posts().len(), 2);
    rig.fake.verify();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_that_posted_some_members_is_not_reoffered_after_a_5xx() {
    let rig = Rig::new().await;
    for (n, c) in [(1, 'a'), (2, 'b'), (3, 'c')] {
        rig.fake.add_pr(REPO, n, &head(c), "dependabot[bot]");
    }
    rig.fake.script_posts(vec![
        PostReply::Status(502, vec![]),
        PostReply::Created,
        PostReply::Created,
    ]);
    let d = rig.propose(batch(vec![
        pr(1, &head('a')),
        pr(2, &head('b')),
        pr(3, &head('c')),
    ]));
    rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
    rig.settle().await;

    assert_eq!(
        rig.fake.posts().len(),
        3,
        "later members are still attempted"
    );
    let after = rig.get(&d.id);
    assert_eq!(
        after.state,
        DecisionState::NotPosted,
        "partly posted: terminal, not re-offered"
    );
    let o = after.outcome.unwrap();
    assert_eq!(o.reason, Some(NotPosted::GithubUnreachable));
    assert_eq!(
        o.per_pr,
        vec![
            (1, PrResult::GithubUnreachable),
            (2, PrResult::Posted),
            (3, PrResult::Posted)
        ]
    );
    assert_eq!(o.review_ids.len(), 2);
    rig.fake.verify();
}

// ── 13: refused answers send nothing ─────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_decision_or_an_answer_not_offered_sends_nothing() {
    let rig = Rig::new().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    rig.fake.add_pr(REPO, 8, &h, "alice");
    let stale = rig.propose(approve(pr(7, &h)));
    let other = rig.propose(approve(pr(8, &h)));
    let queue = [PrQueueItem {
        repo: REPO.into(),
        number: 8,
        head_sha: h.clone(),
        ..Default::default()
    }];
    assert_eq!(rig.store.observe_queue(&queue), 1);

    assert_eq!(
        rig.engine.answer(&stale.id, Answer::Approve, mac(MAC_NAME)),
        AnswerResult::Stale
    );
    assert_eq!(
        rig.engine
            .answer(&other.id, Answer::RequestChanges, mac(MAC_NAME)),
        AnswerResult::NotOffered
    );
    assert_eq!(
        rig.engine
            .answer(&random_id(), Answer::Approve, mac(MAC_NAME)),
        AnswerResult::NotOpen
    );
    rig.settle().await;
    assert_eq!(rig.fake.count(), 0, "a refused answer sends nothing");
    assert_eq!(rig.get(&other.id).state, DecisionState::Open);
    rig.fake.verify();
}

// ── 15: nothing private reaches the logs ──────────────────────────────────────

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[test]
fn no_title_author_reasoning_body_comment_or_path_reaches_the_logs_even_at_trace() {
    use tracing_subscriber::filter::Targets;
    use tracing_subscriber::prelude::*;

    let cap = Captured::default();
    let subscriber = tracing_subscriber::registry().with(
        tracing_subscriber::fmt::layer()
            .with_writer(cap.clone())
            .with_ansi(false)
            .with_filter(Targets::new().with_target("nostromo", tracing::Level::TRACE)),
    );
    let _guard = tracing::subscriber::set_default(subscriber);
    // One thread: every task the engine spawns logs into this subscriber.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let salt: String = random_id()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let mk = |what: &str| format!("Zq{what}{salt}");
    let (title, author, reasoning, body, cbody, pseg, gh) = (
        mk("title"),
        mk("author"),
        mk("reasoning"),
        mk("body"),
        mk("cbody"),
        mk("path"),
        mk("ghtext"),
    );
    let path = format!("src/{pseg}.rs");

    let events: Vec<PostEvent> = rt.block_on(async {
        tokio::spawn(async {
            tracing::trace!(target: "nostromo::redd_capture_canary", "capture canary");
        })
        .await
        .unwrap();

        let rig = Rig::armed().await;
        rig.fake.lock().canary = Some(gh.clone());
        let mut events = rig.store.subscribe_events();
        let marked = |number: u64, h: &str, rec: Recommendation| {
            rig.fake.add_pr(REPO, number, h, &author);
            let mut p = pr(number, h);
            p.title = title.clone();
            p.author = author.clone();
            let draft = match rec {
                Recommendation::RequestChanges => ReviewDraft {
                    event: ReviewEvent::RequestChanges,
                    ..approve_draft()
                },
                _ => approve_draft(),
            };
            let draft = ReviewDraft {
                body: body.clone(),
                comments: vec![InlineComment {
                    path: path.clone(),
                    line: 5,
                    side: Side::Right,
                    body: cbody.clone(),
                }],
                ..draft
            };
            let mut n = single(rec, Some(draft), p);
            n.reasoning = reasoning.clone();
            rig.propose(n)
        };

        // Posted.
        let a = marked(7, &head('a'), Recommendation::Approve);
        rig.engine.answer(&a.id, Answer::Approve, mac(MAC_NAME));
        rig.settle().await;
        assert_eq!(rig.get(&a.id).state, DecisionState::Posted);
        // Refused by GitHub (anchor gone).
        let b = marked(8, &head('b'), Recommendation::RequestChanges);
        rig.fake.script_posts(vec![PostReply::Status(422, vec![])]);
        rig.engine
            .answer(&b.id, Answer::RequestChanges, mac(MAC_NAME));
        rig.settle().await;
        assert_eq!(reason(&rig.get(&b.id)), Some(NotPosted::AnchorGone));
        // Refused by the live read (head moved).
        let c = marked(9, &head('c'), Recommendation::Approve);
        rig.fake.edit(REPO, 9, |p| p.head = head('e'));
        rig.engine.answer(&c.id, Answer::Approve, mac(MAC_NAME));
        rig.settle().await;
        assert_eq!(reason(&rig.get(&c.id)), Some(NotPosted::HeadMoved));
        // Refused by auto's CI rule.
        let d = marked(10, &head('d'), Recommendation::Approve);
        rig.fake.edit(REPO, 10, |p| {
            p.check_runs =
                vec![json!({"name": "ci", "status": "completed", "conclusion": "failure"})]
        });
        rig.engine.answer_auto(&d.id, GRANT);
        rig.settle().await;
        assert_eq!(rig.get(&d.id).auto_skip, Some(AutoSkip::CiNotGreen));
        // Refused answers.
        rig.engine.answer(&a.id, Answer::Approve, mac(MAC_NAME));
        rig.engine
            .answer(&d.id, Answer::RequestChanges, mac(MAC_NAME));
        rig.settle().await;
        rig.fake.verify();
        drain(&mut events)
    });

    let logs = String::from_utf8(cap.0.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("capture canary"),
        "the capture must see TRACE events from spawned tasks, or this test proves nothing"
    );
    for (what, marker) in [
        ("title", &title),
        ("author", &author),
        ("reasoning", &reasoning),
        ("review body", &body),
        ("comment body", &cbody),
        ("comment path", &pseg),
        ("GitHub's response text", &gh),
    ] {
        assert!(
            !logs.contains(marker.as_str()),
            "the {what} reached the logs:\n{logs}"
        );
    }
    assert!(events.len() >= 4);
    for e in &events {
        let text = serde_json::to_string(e).unwrap();
        for marker in [&title, &author, &reasoning, &body, &cbody, &pseg, &gh] {
            assert!(
                !text.contains(marker.as_str()),
                "a PostEvent carries private text: {text}"
            );
        }
    }
}

// ── 16-19: auto mode ──────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn auto_posts_exactly_the_recommended_review_once_under_its_grant() {
    let rig = Rig::armed().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    let d = rig.propose(approve(pr(7, &h)));
    let mut events = rig.store.subscribe_events();

    assert_eq!(
        rig.engine.answer_auto(&d.id, GRANT),
        AutoAnswerResult::Accepted(Answer::Approve)
    );
    rig.settle().await;

    let review = review_for(&d, Answer::Approve).unwrap();
    let posts = rig.fake.posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(
        posts[0].body,
        serde_json::to_vec(&post_body(&review, &h)).unwrap()
    );

    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::Posted);
    let ans = after.answered.as_ref().unwrap();
    assert_eq!(ans.by, auto_by());
    assert_eq!(ans.grant_id.as_deref(), Some(GRANT));
    let o = after.outcome.as_ref().unwrap();
    assert_eq!(o.posted_digests, vec![review_digest(&review)]);
    assert_eq!(o.review_ids, rig.fake.created());
    assert_eq!(rig.approvals().len(), 1);

    // CI was read live, and the gate was asked immediately before the POST.
    let reqs = rig.fake.requests();
    let runs = position(
        &reqs,
        "GET",
        &format!("/repos/acme/web/commits/{h}/check-runs"),
    );
    let post = position(&reqs, "POST", "/repos/acme/web/pulls/7/reviews");
    assert!(runs < post);
    let calls = rig.gate.calls();
    assert_eq!(calls.len(), 1, "the gate is asked once per POST");
    assert_eq!(calls[0].0, GRANT);
    assert_eq!(
        calls[0].1, post,
        "the very next request after the gate is the POST"
    );

    let evs = drain(&mut events);
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0].trigger, PostEventTrigger::Auto);
    assert_eq!(evs[0].grant_id.as_deref(), Some(GRANT));
    assert_eq!(evs[0].per_pr[0].result, PrResult::Posted);
    assert_eq!(evs[0].per_pr[0].digest, Some(review_digest(&review)));
    rig.fake.verify();
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_request_changes_posts_the_draft_whatever_ci_says() {
    let rig = Rig::armed().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    rig.fake.edit(REPO, 7, |p| {
        p.check_runs = vec![json!({"name": "ci", "status": "completed", "conclusion": "failure"})];
    });
    let d = rig.propose(request_changes(pr(7, &h)));
    assert_eq!(
        rig.engine.answer_auto(&d.id, GRANT),
        AutoAnswerResult::Accepted(Answer::RequestChanges)
    );
    rig.settle().await;
    let posts = rig.fake.posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(
        posts[0].body,
        serde_json::to_vec(&post_body(
            &review_for(&d, Answer::RequestChanges).unwrap(),
            &h
        ))
        .unwrap()
    );
    assert_eq!(rig.get(&d.id).state, DecisionState::Posted);
    assert!(rig.approvals().is_empty());
    rig.fake.verify();
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_never_approves_unless_live_ci_is_green_and_a_person_can_still_answer() {
    let run = |status: &str, conclusion: Option<&str>| json!({"name": "ci", "status": status, "conclusion": conclusion});
    let cases: Vec<(&str, Vec<Value>, Vec<Value>)> = vec![
        ("a pending check", vec![run("in_progress", None)], vec![]),
        (
            "a failing check",
            vec![run("completed", Some("failure"))],
            vec![],
        ),
        ("no checks at all", vec![], vec![]),
        (
            "a failing commit status",
            green_runs(),
            vec![json!({"context": "legacy", "state": "failure"})],
        ),
        (
            "a pending commit status",
            green_runs(),
            vec![json!({"context": "legacy", "state": "pending"})],
        ),
    ];
    for (what, runs, statuses) in cases {
        let rig = Rig::armed().await;
        let h = head('a');
        rig.fake.add_pr(REPO, 7, &h, "alice");
        rig.fake.edit(REPO, 7, |p| {
            p.check_runs = runs.clone();
            p.statuses = statuses.clone();
        });
        let d = rig.propose(approve(pr(7, &h)));
        let mut events = rig.store.subscribe_events();

        assert_eq!(
            rig.engine.answer_auto(&d.id, GRANT),
            AutoAnswerResult::Accepted(Answer::Approve)
        );
        rig.settle().await;
        assert!(rig.fake.posts().is_empty(), "{what}: no POST");
        let after = rig.get(&d.id);
        assert_reoffered(&d, &after);
        assert_eq!(after.auto_skip, Some(AutoSkip::CiNotGreen), "{what}");
        let evs = drain(&mut events);
        assert_eq!(evs.len(), 1, "{what}: one PostEvent");
        assert_eq!(evs[0].trigger, PostEventTrigger::Auto);
        assert_eq!(evs[0].per_pr[0].result, PrResult::CiNotGreen);

        assert_eq!(
            rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME)),
            AnswerResult::Accepted,
            "{what}"
        );
        rig.settle().await;
        assert_eq!(rig.fake.posts().len(), 1, "{what}: a person's answer posts");
        assert_eq!(rig.get(&d.id).state, DecisionState::Posted);
        rig.fake.verify();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_turned_off_at_the_moment_of_the_post_posts_nothing_and_reoffers() {
    let rig = Rig::with_gate(vec![false], true).await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    let d = rig.propose(approve(pr(7, &h)));
    rig.engine.answer_auto(&d.id, GRANT);
    rig.settle().await;
    assert!(rig.fake.posts().is_empty());
    let after = rig.get(&d.id);
    assert_reoffered(&d, &after);
    assert_eq!(after.auto_skip, Some(AutoSkip::TurnedOff));
    assert_eq!(rig.gate.calls().len(), 1);
    assert!(rig.approvals().is_empty());
    rig.fake.verify();
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_turned_off_mid_batch_keeps_what_posted_and_reads_nothing_more() {
    let rig = Rig::with_gate(vec![true, false], true).await;
    for (n, c) in [(1, 'a'), (2, 'b'), (3, 'c')] {
        rig.fake.add_pr(REPO, n, &head(c), "dependabot[bot]");
    }
    let d = rig.propose(batch(vec![
        pr(1, &head('a')),
        pr(2, &head('b')),
        pr(3, &head('c')),
    ]));
    assert_eq!(
        rig.engine.answer_auto(&d.id, GRANT),
        AutoAnswerResult::Accepted(Answer::Approve)
    );
    rig.settle().await;

    let posts = rig.fake.posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].path, "/repos/acme/web/pulls/1/reviews");
    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::NotPosted);
    let o = after.outcome.unwrap();
    assert_eq!(o.reason, Some(NotPosted::TurnedOff));
    assert_eq!(
        o.per_pr,
        vec![
            (1, PrResult::Posted),
            (2, PrResult::TurnedOff),
            (3, PrResult::TurnedOff)
        ]
    );
    assert_eq!(o.review_ids, rig.fake.created(), "member 1 stays posted");
    assert_eq!(rig.gate.calls().len(), 2);
    let c = head('c');
    assert!(
        rig.fake
            .requests()
            .iter()
            .all(|r| !r.path.starts_with("/repos/acme/web/pulls/3") && !r.path.contains(&c)),
        "nothing more is read after the gate turned off"
    );
    rig.fake.verify();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_own_pr_is_never_auto_posted() {
    let rig = Rig::armed().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, ME);
    let mut p = pr(7, &h);
    p.author = ME.into();
    let d = rig.propose(approve(p));
    rig.engine.answer_auto(&d.id, GRANT);
    rig.settle().await;
    assert!(rig.fake.posts().is_empty());
    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::NotPosted);
    assert_eq!(reason(&after), Some(NotPosted::OwnPr));
    rig.fake.verify();
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_reads_the_live_head_and_never_posts_on_a_head_that_moved() {
    let rig = Rig::armed().await;
    // CI on the fake is green, so only the head check stands between auto and a POST.
    rig.fake.add_pr(REPO, 7, &head('b'), "alice");
    let d = rig.propose(approve(pr(7, &head('a'))));
    rig.engine.answer_auto(&d.id, GRANT);
    rig.settle().await;
    assert!(rig.fake.posts().is_empty());
    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::NotPosted);
    assert_eq!(reason(&after), Some(NotPosted::HeadMoved));
    assert!(rig.approvals().is_empty());
    rig.fake.verify();
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_on_a_left_decision_is_refused_and_sends_nothing() {
    let rig = Rig::armed().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    let d = rig.propose(approve(pr(7, &h)));
    rig.engine.answer(&d.id, Answer::Leave, mac(MAC_NAME));
    assert_eq!(
        rig.engine.answer_auto(&d.id, GRANT),
        AutoAnswerResult::NotOpen
    );
    let skip = rig.propose(single(Recommendation::Skip, None, pr(8, &head('b'))));
    assert_eq!(skip.state, DecisionState::Left);
    assert_eq!(
        rig.engine.answer_auto(&skip.id, GRANT),
        AutoAnswerResult::NotOpen
    );
    rig.settle().await;
    assert_eq!(rig.fake.count(), 0);
    assert!(rig.gate.calls().is_empty());
    rig.fake.verify();
}
