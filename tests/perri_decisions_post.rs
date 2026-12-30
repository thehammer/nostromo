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
    /// The review is created (as with `Created`), then GitHub answers this
    /// 5xx: the POST failed from the caller's side but the review exists.
    StatusAfterCreating(u16),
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
    /// Answer the reviews list with this status, but only once a review POST
    /// for this PR has been seen (a list that goes dark after the POST).
    reviews_status_after_post: Option<u16>,
    /// A review POST for this PR has been seen (whatever it answered).
    posted: bool,
    /// Move the head to this sha once the head's check runs have been read.
    move_head_on_check_runs: Option<String>,
    /// Move the head to this sha once the reviews list has been read.
    move_head_on_reviews: Option<String>,
    /// The `total_count` the check runs claim (default: how many there are).
    check_runs_total: Option<usize>,
    /// The `total_count` the combined status claims (default: how many).
    statuses_total: Option<usize>,
}

#[derive(Clone, Debug)]
struct Rec {
    method: String,
    path: String,
    query: String,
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
    /// The login `GET /user` answers (default: `ME`).
    login: Option<String>,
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
            query: req.url.query().unwrap_or("").to_string(),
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
            ("GET", ["user"]) => {
                let login = st.login.clone().unwrap_or_else(|| ME.to_string());
                ok(json!({"login": login, "id": 1, "name": canary}))
            }
            ("GET", ["repos", o, n, "pulls", num]) => {
                let Some(k) = pr_key(o, n, num) else {
                    return unexpected(&mut st);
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
                    return unexpected(&mut st);
                };
                let page = query("page").unwrap_or(1).max(1);
                let per = query("per_page").unwrap_or(30);
                match st.prs.get_mut(&k) {
                    None => not_found(),
                    Some(p) => {
                        let status = p
                            .reviews_status
                            .or(p.reviews_status_after_post.filter(|_| p.posted));
                        match status {
                            Some(s) => {
                                ResponseTemplate::new(s).set_body_json(json!({"message": canary}))
                            }
                            None => {
                                let list: Vec<Value> = p
                                    .reviews
                                    .iter()
                                    .skip((page - 1) * per)
                                    .take(per)
                                    .cloned()
                                    .collect();
                                if let Some(to) = p.move_head_on_reviews.take() {
                                    p.head = to;
                                }
                                ok(Value::Array(list))
                            }
                        }
                    }
                }
            }
            ("POST", ["repos", o, n, "pulls", num, "reviews"]) => {
                let Some(k) = pr_key(o, n, num) else {
                    return unexpected(&mut st);
                };
                if !st.prs.contains_key(&k) {
                    return not_found();
                }
                let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
                let reply = st.post_replies.pop_front().unwrap_or(PostReply::Created);
                st.prs.get_mut(&k).unwrap().posted = true;
                match reply {
                    PostReply::Created
                    | PostReply::CreatedSilently
                    | PostReply::StatusAfterCreating(_) => {
                        st.next_id += 1;
                        let id = 9000 + st.next_id;
                        st.created.push(id);
                        let state = match body["event"].as_str() {
                            Some("REQUEST_CHANGES") => "CHANGES_REQUESTED",
                            _ => "APPROVED",
                        };
                        if !matches!(reply, PostReply::CreatedSilently) {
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
                        if let PostReply::StatusAfterCreating(code) = reply {
                            return ResponseTemplate::new(code)
                                .set_body_json(json!({"message": canary}));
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
                let page = query("page").unwrap_or(1).max(1);
                let per = query("per_page").unwrap_or(30).max(1);
                match st
                    .prs
                    .iter_mut()
                    .find(|((r, _), p)| *r == repo && p.head == *sha)
                {
                    None => ok(json!({"total_count": 0, "check_runs": []})),
                    Some((_, p)) => {
                        let total = p.check_runs_total.unwrap_or(p.check_runs.len());
                        let runs: Vec<Value> = p
                            .check_runs
                            .iter()
                            .skip((page - 1) * per)
                            .take(per)
                            .cloned()
                            .collect();
                        if let Some(to) = p.move_head_on_check_runs.take() {
                            p.head = to;
                        }
                        ok(json!({"total_count": total, "check_runs": runs}))
                    }
                }
            }
            ("GET", ["repos", o, n, "commits", sha, "status"]) => {
                let repo = format!("{o}/{n}");
                let (statuses, total): (Vec<Value>, usize) = st
                    .prs
                    .iter()
                    .find(|((r, _), p)| *r == repo && p.head == *sha)
                    .map(|(_, p)| {
                        (
                            p.statuses.clone(),
                            p.statuses_total.unwrap_or(p.statuses.len()),
                        )
                    })
                    .unwrap_or_default();
                ok(json!({
                    "state": "pending",
                    "sha": sha,
                    "total_count": total,
                    "statuses": statuses,
                }))
            }
            _ => unexpected(&mut st),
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
                reviews_status_after_post: None,
                posted: false,
                move_head_on_check_runs: None,
                move_head_on_reviews: None,
                check_runs_total: None,
                statuses_total: None,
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
    ) -> u64 {
        let mut id = 0;
        self.edit(repo, number, |p| {
            id = 100 + p.reviews.len() as u64;
            p.reviews.push(json!({
                "id": id,
                "user": {"login": login},
                "commit_id": commit,
                "submitted_at": github_time(at),
                "state": state,
                "body": "",
            }));
        });
        id
    }

    /// What `GET /user` answers from now on.
    fn set_login(&self, login: &str) {
        self.lock().login = Some(login.to_string());
    }

    /// How many requests this method and path (any query) have seen.
    fn count_of(&self, method: &str, path: &str) -> usize {
        self.requests()
            .iter()
            .filter(|r| r.method == method && r.path == path)
            .count()
    }

    /// `METHOD path` of every request, in order, without `GET /user`.
    fn sequence(&self) -> Vec<String> {
        self.requests()
            .iter()
            .filter(|r| !(r.method == "GET" && r.path == "/user"))
            .map(|r| format!("{} {}", r.method, r.path))
            .collect()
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
    std::iter::repeat_n(c, 40).collect()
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
    lost_outcome_with(auto, reply, reviews_status, |_, _| {}).await
}

/// `lost_outcome`, with `after_crash` run on the fake once the POST went out
/// and before the daemon restarts (reviews that appear in between).
async fn lost_outcome_with(
    auto: bool,
    reply: PostReply,
    reviews_status: Option<u16>,
    after_crash: impl FnOnce(&Fake, &PerriDecision),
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
    after_crash(&rig.fake, &d);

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

// ── hardening ─────────────────────────────────────────────────────────────────
//
// Each test below says what the first merged engine did wrong. A few are
// guards (marked) that the merged engine already passed: they keep the fix from
// over-refusing.

/// Poll `f` every 10 ms for at most 10 s.
async fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for: {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn reviews_path(number: u64) -> String {
    format!("/repos/acme/web/pulls/{number}/reviews")
}

/// Reads of the PR's reviews list after the first POST to it.
fn review_reads_after_the_post(fake: &Fake, number: u64) -> usize {
    let reqs = fake.requests();
    let path = reviews_path(number);
    let Some(post) = reqs
        .iter()
        .position(|r| r.method == "POST" && r.path == path)
    else {
        return 0;
    };
    reqs[post + 1..]
        .iter()
        .filter(|r| r.method == "GET" && r.path == path)
        .count()
}

/// The rig's engine with its own reconcile pacing.
fn engine_with_retry(rig: &Rig, retry: Duration, attempts: u32) -> Arc<Engine> {
    let token: TokenSource = Arc::new(|| Some(CRED.to_string()));
    let gate: Arc<dyn AutoGate> = rig.gate.clone();
    let mut cfg = EngineConfig::new(rig.uri.clone(), token, Some(rig.perri_dir()));
    cfg.gate = gate;
    cfg.reconcile_retry = retry;
    cfg.reconcile_attempts = attempts;
    Engine::new(Arc::clone(&rig.store), cfg)
}

fn secs_after(d: &PerriDecision, s: i64) -> DateTime<Utc> {
    d.created_at + chrono::Duration::seconds(s)
}

// ── the fake itself ──────────────────────────────────────────────────────────

// Guard: the merged fake already flagged these. Kept because every other test
// leans on `verify()` to prove the engine never merges or calls GraphQL.
#[tokio::test(flavor = "multi_thread")]
async fn the_fakes_catch_all_flags_a_merge_and_a_graphql_call() {
    let rig = Rig::new().await;
    let http = reqwest::Client::new();
    let merge = http
        .put(format!("{}/repos/acme/web/pulls/7/merge", rig.uri))
        .json(&json!({"merge_method": "squash"}))
        .send()
        .await
        .unwrap();
    let graphql = http
        .post(format!("{}/graphql", rig.uri))
        .json(&json!({"query": "{ viewer { login } }"}))
        .send()
        .await
        .unwrap();
    assert_eq!(merge.status().as_u16(), 418);
    assert_eq!(graphql.status().as_u16(), 418);

    let flagged = rig.fake.lock().unexpected.clone();
    assert!(
        flagged.contains(&"PUT /repos/acme/web/pulls/7/merge".to_string()),
        "{flagged:?}"
    );
    assert!(
        flagged.contains(&"POST /graphql".to_string()),
        "{flagged:?}"
    );
    let verdict = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| rig.fake.verify()));
    assert!(
        verdict.is_err(),
        "verify() must fail after a merge or GraphQL call"
    );
}

// ── 1: reconcile matches the review's state to the decision's event ──────────

async fn assert_a_thread_reply_alone_is_not_a_posted_review(auto: bool) {
    let (rig, d) = lost_outcome_with(auto, PostReply::CreatedSilently, None, |fake, d| {
        fake.add_review(REPO, 7, ME, &head('a'), secs_after(d, 2), "COMMENTED");
    })
    .await;
    rig.settle().await;
    let after = rig.get(&d.id);
    assert_eq!(
        after.state,
        DecisionState::NotPosted,
        "a COMMENTED review is not an approval"
    );
    assert_eq!(reason(&after), Some(NotPosted::OutcomeUnknown));
    let o = after.outcome.unwrap();
    assert!(o.review_ids.is_empty(), "no review id is claimed");
    assert!(o.posted_digests.is_empty(), "no digest is claimed");
    assert_eq!(
        rig.fake.posts().len(),
        1,
        "one POST in total, never a second"
    );
    rig.fake.verify();
}

// Merged: any own review since the decision, a COMMENTED thread reply included,
// reconciled the decision as `posted` with its id and digest.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_outcome_with_only_a_thread_reply_on_github_is_not_reconciled_as_posted() {
    assert_a_thread_reply_alone_is_not_a_posted_review(false).await;
}

// Merged: as above, for an auto answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_auto_outcome_with_only_a_thread_reply_on_github_is_not_reconciled_as_posted() {
    assert_a_thread_reply_alone_is_not_a_posted_review(true).await;
}

// Merged: an own APPROVED review counted for a request-changes decision too.
// (The CHANGES_REQUESTED case is a guard the merged engine passed.)
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_request_changes_outcome_counts_only_a_changes_requested_review() {
    for (state, posted) in [("APPROVED", false), ("CHANGES_REQUESTED", true)] {
        let mut rig = Rig::new().await;
        let h = head('a');
        rig.fake.add_pr(REPO, 7, &h, "alice");
        rig.fake.script_posts(vec![PostReply::CreatedSilently]);
        let d = rig.propose(request_changes(pr(7, &h)));
        rig.engine.inject_crash_after_post();
        assert_eq!(
            rig.engine
                .answer(&d.id, Answer::RequestChanges, mac(MAC_NAME)),
            AnswerResult::Accepted
        );
        rig.settle().await;
        assert_eq!(rig.get(&d.id).state, DecisionState::Posting);
        let id = rig
            .fake
            .add_review(REPO, 7, ME, &h, secs_after(&d, 2), state);

        rig.restart();
        rig.engine.reconcile_on_start(Duration::from_secs(5)).await;
        rig.settle().await;

        let after = rig.get(&d.id);
        let o = after.outcome.clone().unwrap();
        if posted {
            assert_eq!(after.state, DecisionState::Posted, "{state}");
            assert_eq!(o.review_ids, vec![id]);
            assert_eq!(
                o.posted_digests,
                vec![review_digest(
                    &review_for(&d, Answer::RequestChanges).unwrap()
                )]
            );
        } else {
            assert_eq!(after.state, DecisionState::NotPosted, "{state}");
            assert_eq!(reason(&after), Some(NotPosted::OutcomeUnknown), "{state}");
            assert!(o.review_ids.is_empty(), "{state}");
            assert!(o.posted_digests.is_empty(), "{state}");
        }
        assert_eq!(rig.fake.posts().len(), 1, "{state}");
        rig.fake.verify();
    }
}

// Merged: member 2's thread reply counted as its approval, so the whole batch
// was reconciled as posted with two ids and two digests.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_batch_outcome_records_only_the_members_with_a_matching_own_review() {
    let mut rig = Rig::new().await;
    rig.fake.add_pr(REPO, 1, &head('a'), "dependabot[bot]");
    rig.fake.add_pr(REPO, 2, &head('b'), "dependabot[bot]");
    rig.fake.script_posts(vec![PostReply::CreatedSilently]);
    let d = rig.propose(batch(vec![pr(1, &head('a')), pr(2, &head('b'))]));
    rig.engine.inject_crash_after_post();
    assert_eq!(
        rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME)),
        AnswerResult::Accepted
    );
    rig.settle().await;
    assert_eq!(rig.fake.posts().len(), 1);
    assert_eq!(rig.get(&d.id).state, DecisionState::Posting);
    // Member 1's approval is on GitHub; member 2 only has a thread reply.
    let approved = rig
        .fake
        .add_review(REPO, 1, ME, &head('a'), secs_after(&d, 2), "APPROVED");
    rig.fake
        .add_review(REPO, 2, ME, &head('b'), secs_after(&d, 2), "COMMENTED");

    rig.restart();
    rig.engine.reconcile_on_start(Duration::from_secs(5)).await;
    rig.settle().await;

    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::NotPosted);
    assert_eq!(reason(&after), Some(NotPosted::OutcomeUnknown));
    let o = after.outcome.unwrap();
    assert_eq!(o.review_ids, vec![approved], "only member 1's review");
    assert_eq!(
        o.posted_digests,
        vec![review_digest(&PostedReview::bare_approval())],
        "exactly one digest"
    );
    assert_eq!(rig.fake.posts().len(), 1);
    rig.fake.verify();
}

// Merged: the answer was the FIRST own review's (a thread reply is Unknown; an
// approval after it was ignored; an approval before a later change request won).
// The only-a-reply case is a guard the merged engine passed.
#[tokio::test(flavor = "multi_thread")]
async fn answered_on_github_reports_the_latest_own_approval_or_changes_request_else_unknown() {
    /// What the case is, the own reviews (state, seconds after the decision), the answer.
    type Case = (&'static str, Vec<(&'static str, i64)>, Answer);
    let cases: Vec<Case> = vec![
        (
            "a thread reply, then an approval",
            vec![("COMMENTED", 1), ("APPROVED", 2)],
            Answer::Approve,
        ),
        (
            "an approval, then changes requested, then a thread reply",
            vec![("APPROVED", 1), ("CHANGES_REQUESTED", 3), ("COMMENTED", 4)],
            Answer::RequestChanges,
        ),
        (
            "only a thread reply",
            vec![("COMMENTED", 2)],
            Answer::Unknown,
        ),
    ];
    for (what, reviews, want) in cases {
        let rig = Rig::new().await;
        let h = head('a');
        rig.fake.add_pr(REPO, 7, &h, "alice");
        let d = rig.propose(approve(pr(7, &h)));
        for (state, at) in &reviews {
            rig.fake
                .add_review(REPO, 7, ME, &h, secs_after(&d, *at), state);
        }

        rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
        rig.settle().await;

        assert!(
            rig.fake.posts().is_empty(),
            "{what}: no POST over an own review"
        );
        let after = rig.get(&d.id);
        assert_eq!(after.state, DecisionState::AnsweredOnGithub, "{what}");
        let by = after.answered.as_ref().unwrap();
        assert_eq!(by.by.kind, AnsweredByKind::Github, "{what}");
        assert_eq!(by.answer, want, "{what}");
        rig.fake.verify();
    }
}

// Merged: a batch claimed its FIRST member's answer, so one approved and one
// change-requested member read as `approve`. (The agreeing cases are guards.)
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_answered_on_github_reports_the_common_answer_or_unknown_when_members_differ() {
    let cases = [
        ("both approved", "APPROVED", "APPROVED", Answer::Approve),
        (
            "both changes requested",
            "CHANGES_REQUESTED",
            "CHANGES_REQUESTED",
            Answer::RequestChanges,
        ),
        (
            "approved, then changes requested",
            "APPROVED",
            "CHANGES_REQUESTED",
            Answer::Unknown,
        ),
        (
            "changes requested, then approved",
            "CHANGES_REQUESTED",
            "APPROVED",
            Answer::Unknown,
        ),
    ];
    for (what, first, second, want) in cases {
        let rig = Rig::new().await;
        rig.fake.add_pr(REPO, 1, &head('a'), "dependabot[bot]");
        rig.fake.add_pr(REPO, 2, &head('b'), "dependabot[bot]");
        let d = rig.propose(batch(vec![pr(1, &head('a')), pr(2, &head('b'))]));
        rig.fake
            .add_review(REPO, 1, ME, &head('a'), secs_after(&d, 2), first);
        rig.fake
            .add_review(REPO, 2, ME, &head('b'), secs_after(&d, 2), second);

        rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
        rig.settle().await;

        assert!(rig.fake.posts().is_empty(), "{what}");
        let after = rig.get(&d.id);
        assert_eq!(after.state, DecisionState::AnsweredOnGithub, "{what}");
        assert_eq!(after.answered.as_ref().unwrap().answer, want, "{what}");
        rig.fake.verify();
    }
}

// ── 2: a 5xx or a lost response is reconciled before it is decided ───────────

// Merged: a 5xx re-offered the decision at once even though the review was
// created, so the review GitHub holds was never recorded as this decision's.
#[tokio::test(flavor = "multi_thread")]
async fn a_5xx_after_github_created_the_review_is_reconciled_as_posted_with_one_post() {
    for (request_changes_answer, code) in [(false, 500), (false, 502), (true, 503)] {
        let rig = Rig::new().await;
        let h = head('a');
        rig.fake.add_pr(REPO, 7, &h, "alice");
        rig.fake
            .script_posts(vec![PostReply::StatusAfterCreating(code)]);
        let (d, answer) = if request_changes_answer {
            (
                rig.propose(request_changes(pr(7, &h))),
                Answer::RequestChanges,
            )
        } else {
            (rig.propose(approve(pr(7, &h))), Answer::Approve)
        };

        assert_eq!(
            rig.engine.answer(&d.id, answer, mac(MAC_NAME)),
            AnswerResult::Accepted
        );
        rig.settle().await;

        let after = rig.get(&d.id);
        assert_eq!(after.state, DecisionState::Posted, "{code}");
        let o = after.outcome.unwrap();
        assert_eq!(o.review_ids, rig.fake.created(), "{code}: the review's id");
        assert_eq!(
            o.posted_digests,
            vec![review_digest(&review_for(&d, answer).unwrap())],
            "{code}: the decision's digest"
        );
        assert_eq!(rig.fake.posts().len(), 1, "{code}: one POST in total");
        assert_eq!(
            rig.approvals().len(),
            if request_changes_answer { 0 } else { 1 },
            "{code}: the approval signal follows an approve only"
        );
        assert_eq!(
            review_reads_after_the_post(&rig.fake, 7),
            1,
            "{code}: one reconcile read"
        );
        rig.fake.verify();
    }
}

// Merged: a 5xx never read the reviews again before re-offering.
#[tokio::test(flavor = "multi_thread")]
async fn a_5xx_with_no_review_on_github_is_reoffered_after_one_reconcile_read() {
    for code in [500, 502, 503] {
        let rig = Rig::new().await;
        let h = head('a');
        rig.fake.add_pr(REPO, 7, &h, "alice");
        rig.fake.script_posts(vec![PostReply::Status(code, vec![])]);
        let d = rig.propose(approve(pr(7, &h)));

        rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
        rig.settle().await;

        let after = rig.get(&d.id);
        assert_reoffered(&d, &after);
        assert_eq!(reason(&after), Some(NotPosted::GithubUnreachable), "{code}");
        assert_eq!(rig.fake.posts().len(), 1, "{code}");
        assert_eq!(
            review_reads_after_the_post(&rig.fake, 7),
            1,
            "{code}: the reviews are read once, after the POST, before re-offering"
        );
        assert!(rig.approvals().is_empty(), "{code}");
        rig.fake.verify();
    }
}

// Merged: re-offered the decision (`open`) while GitHub may hold the review,
// inviting a second approval.
#[tokio::test(flavor = "multi_thread")]
async fn a_5xx_when_the_reviews_cannot_be_read_keeps_the_decision_posting_and_is_not_reoffered() {
    let mut rig = Rig::new().await;
    // Background reconcile sleeps for an hour: this test never waits on it.
    rig.engine = engine_with_retry(&rig, Duration::from_secs(3600), 12);
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    rig.fake.script_posts(vec![PostReply::Status(502, vec![])]);
    rig.fake
        .edit(REPO, 7, |p| p.reviews_status_after_post = Some(500));
    let d = rig.propose(approve(pr(7, &h)));

    assert_eq!(
        rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME)),
        AnswerResult::Accepted
    );
    wait_until("the unreadable outcome is recorded", || {
        let now = rig.get(&d.id);
        now.state != DecisionState::Posting || reason(&now).is_some()
    })
    .await;

    let now = rig.get(&d.id);
    assert_eq!(
        now.state,
        DecisionState::Posting,
        "unreadable: the decision stays posting"
    );
    assert_eq!(reason(&now), Some(NotPosted::GithubUnreachable));
    assert_eq!(rig.fake.posts().len(), 1);
    assert_eq!(
        review_reads_after_the_post(&rig.fake, 7),
        1,
        "one read, then the background reconcile sleeps first"
    );
    // Not re-offered: nobody can answer it again.
    assert!(matches!(
        rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME)),
        AnswerResult::AnsweredElsewhere { .. }
    ));
    assert_eq!(rig.get(&d.id).state, DecisionState::Posting);
    assert_eq!(rig.fake.posts().len(), 1, "still one POST");
    assert!(rig.approvals().is_empty());
    rig.fake.verify();
}

// Merged: re-offered at once, so nothing ever reconciled the review that exists.
#[tokio::test(flavor = "multi_thread")]
async fn a_posting_decision_left_unreadable_after_a_5xx_is_reconciled_in_the_background() {
    let mut rig = Rig::new().await;
    rig.engine = engine_with_retry(&rig, Duration::from_millis(150), 12);
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    rig.fake
        .script_posts(vec![PostReply::StatusAfterCreating(502)]);
    rig.fake
        .edit(REPO, 7, |p| p.reviews_status_after_post = Some(500));
    let d = rig.propose(approve(pr(7, &h)));

    rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
    wait_until("the unreadable outcome is recorded", || {
        let now = rig.get(&d.id);
        now.state != DecisionState::Posting || reason(&now).is_some()
    })
    .await;
    assert_eq!(rig.get(&d.id).state, DecisionState::Posting);
    assert_eq!(reason(&rig.get(&d.id)), Some(NotPosted::GithubUnreachable));

    // GitHub becomes readable again: the background reconcile finds the review.
    rig.fake
        .edit(REPO, 7, |p| p.reviews_status_after_post = None);
    wait_until("the background reconcile ends the decision", || {
        rig.get(&d.id).state != DecisionState::Posting
    })
    .await;

    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::Posted);
    let o = after.outcome.unwrap();
    assert_eq!(o.review_ids, rig.fake.created());
    assert_eq!(
        o.posted_digests,
        vec![review_digest(&review_for(&d, Answer::Approve).unwrap())]
    );
    assert_eq!(rig.fake.posts().len(), 1, "one POST in total");
    rig.settle().await;
    rig.fake.verify();
}

// A decision held after a 5xx whose background read finds GitHub readable and
// no review is re-offered, as the first read would have done (not ended
// `outcome_unknown`).
#[tokio::test(flavor = "multi_thread")]
async fn a_held_decision_with_no_review_once_github_is_readable_is_reoffered() {
    let mut rig = Rig::new().await;
    rig.engine = engine_with_retry(&rig, Duration::from_millis(150), 12);
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    rig.fake.script_posts(vec![PostReply::Status(502, vec![])]);
    rig.fake
        .edit(REPO, 7, |p| p.reviews_status_after_post = Some(500));
    let d = rig.propose(approve(pr(7, &h)));

    rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
    wait_until("the unreadable outcome is recorded", || {
        let now = rig.get(&d.id);
        now.state != DecisionState::Posting || reason(&now).is_some()
    })
    .await;
    assert_eq!(rig.get(&d.id).state, DecisionState::Posting);

    rig.fake
        .edit(REPO, 7, |p| p.reviews_status_after_post = None);
    wait_until("the background reconcile ends the hold", || {
        rig.get(&d.id).state != DecisionState::Posting
    })
    .await;
    let after = rig.get(&d.id);
    assert_reoffered(&d, &after);
    assert_eq!(reason(&after), Some(NotPosted::GithubUnreachable));
    assert_eq!(rig.fake.posts().len(), 1);
    rig.settle().await;
    rig.fake.verify();
}

// A batch held at member 2 keeps member 1's posted review: when GitHub never
// becomes readable it ends `outcome_unknown` with that review id and digest,
// not with an empty list.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_batch_that_gives_up_keeps_the_reviews_it_already_posted() {
    let mut rig = Rig::new().await;
    rig.engine = engine_with_retry(&rig, Duration::from_millis(50), 3);
    rig.fake.add_pr(REPO, 1, &head('a'), "dependabot[bot]");
    rig.fake.add_pr(REPO, 2, &head('b'), "dependabot[bot]");
    rig.fake
        .script_posts(vec![PostReply::Created, PostReply::Status(502, vec![])]);
    rig.fake
        .edit(REPO, 2, |p| p.reviews_status_after_post = Some(500));
    let d = rig.propose(batch(vec![pr(1, &head('a')), pr(2, &head('b'))]));

    rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
    rig.settle().await;

    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::NotPosted);
    let o = after.outcome.unwrap();
    assert_eq!(o.reason, Some(NotPosted::OutcomeUnknown));
    assert_eq!(
        o.review_ids,
        rig.fake.created(),
        "member 1's review is kept"
    );
    assert_eq!(
        o.posted_digests,
        vec![review_digest(&PostedReview::bare_approval())]
    );
    assert_eq!(rig.fake.posts().len(), 2, "never re-posted");
    rig.fake.verify();
}

// GitHub's clock and this Mac's may disagree: an own review stamped a few
// seconds before the decision was created still ends it before any POST, and
// still proves a lost post.
#[tokio::test(flavor = "multi_thread")]
async fn an_own_review_stamped_seconds_before_the_decision_still_counts() {
    let rig = Rig::new().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    let d = rig.propose(approve(pr(7, &h)));
    rig.fake.add_review(
        REPO,
        7,
        ME,
        &h,
        d.created_at - chrono::Duration::seconds(5),
        "APPROVED",
    );
    rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
    rig.settle().await;
    assert!(rig.fake.posts().is_empty(), "no second approval");
    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::AnsweredOnGithub);
    assert_eq!(after.answered.unwrap().answer, Answer::Approve);
    rig.fake.verify();
}

// Merged: a 404 on the POST was re-offered as `github_unreachable`.
#[tokio::test(flavor = "multi_thread")]
async fn a_404_on_the_post_is_github_refused_and_terminal() {
    let rig = Rig::new().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    rig.fake.script_posts(vec![PostReply::Status(404, vec![])]);
    let d = rig.propose(approve(pr(7, &h)));

    rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
    rig.settle().await;

    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::NotPosted);
    assert_eq!(reason(&after), Some(NotPosted::GithubRefused));
    assert_eq!(rig.fake.posts().len(), 1);
    assert!(rig.approvals().is_empty());
    assert!(matches!(
        rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME)),
        AnswerResult::AnsweredElsewhere { .. }
    ));
    rig.settle().await;
    assert_eq!(rig.fake.posts().len(), 1);
    rig.fake.verify();
}

// ── 3: auto's CI check is strict ─────────────────────────────────────────────

fn check_run(status: &str, conclusion: Option<&str>) -> Value {
    json!({"name": "ci", "status": status, "conclusion": conclusion})
}

fn passing_run() -> Value {
    check_run("completed", Some("success"))
}

fn runs_of(n: usize, conclusion: &str) -> Vec<Value> {
    (0..n)
        .map(|i| json!({"name": format!("job-{i}"), "status": "completed", "conclusion": conclusion}))
        .collect()
}

/// An auto approval of PR 7, after `shape` set up the fake's CI.
async fn auto_approval_with(shape: impl FnOnce(&mut FakePr)) -> (Rig, PerriDecision) {
    let rig = Rig::armed().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    rig.fake.edit(REPO, 7, shape);
    let d = rig.propose(approve(pr(7, &h)));
    assert_eq!(
        rig.engine.answer_auto(&d.id, GRANT),
        AutoAnswerResult::Accepted(Answer::Approve)
    );
    rig.settle().await;
    (rig, d)
}

fn assert_refused_as_not_green(rig: &Rig, d: &PerriDecision, what: &str) {
    assert!(rig.fake.posts().is_empty(), "{what}: no POST");
    let after = rig.get(&d.id);
    assert_reoffered(d, &after);
    assert_eq!(after.auto_skip, Some(AutoSkip::CiNotGreen), "{what}");
    assert!(rig.approvals().is_empty(), "{what}");
    rig.fake.verify();
}

/// Which `page=` values the check-runs route was asked for.
fn check_run_pages(fake: &Fake) -> Vec<usize> {
    fake.requests()
        .iter()
        .filter(|r| r.method == "GET" && r.path.ends_with("/check-runs"))
        .map(|r| {
            r.query
                .split('&')
                .find_map(|kv| kv.strip_prefix("page="))
                .and_then(|v| v.parse().ok())
                .unwrap_or(1)
        })
        .collect()
}

// Merged: only `failure`/pending counted against a run; cancelled, skipped,
// neutral, stale and unrecognised conclusions or states rolled up as green.
#[tokio::test(flavor = "multi_thread")]
async fn auto_does_not_approve_on_anything_but_completed_success() {
    let mystery_status = json!({"context": "legacy", "state": "mystery"});
    let cases: Vec<(&str, Vec<Value>, Vec<Value>)> = vec![
        (
            "a success and a cancelled run",
            vec![passing_run(), check_run("completed", Some("cancelled"))],
            vec![],
        ),
        (
            "a success and a skipped run",
            vec![passing_run(), check_run("completed", Some("skipped"))],
            vec![],
        ),
        (
            "a success and a neutral run",
            vec![passing_run(), check_run("completed", Some("neutral"))],
            vec![],
        ),
        (
            "a success and a stale run",
            vec![passing_run(), check_run("completed", Some("stale"))],
            vec![],
        ),
        (
            "a success and a timed out run",
            vec![passing_run(), check_run("completed", Some("timed_out"))],
            vec![],
        ),
        (
            "a success and a run needing action",
            vec![
                passing_run(),
                check_run("completed", Some("action_required")),
            ],
            vec![],
        ),
        (
            "a completed run with no conclusion",
            vec![passing_run(), check_run("completed", None)],
            vec![],
        ),
        (
            "an unrecognised conclusion",
            vec![passing_run(), check_run("completed", Some("mystery"))],
            vec![],
        ),
        (
            "an unrecognised run status",
            vec![passing_run(), check_run("sleeping", Some("success"))],
            vec![],
        ),
        (
            "only a skipped run",
            vec![check_run("completed", Some("skipped"))],
            vec![],
        ),
        (
            "an unrecognised commit status state",
            green_runs(),
            vec![mystery_status.clone()],
        ),
        (
            "a success and an unrecognised commit status state",
            green_runs(),
            vec![
                json!({"context": "ci/legacy", "state": "success"}),
                mystery_status,
            ],
        ),
        (
            "a commit status in error",
            green_runs(),
            vec![json!({"context": "legacy", "state": "error"})],
        ),
    ];
    for (what, runs, statuses) in cases {
        let (rig, d) = auto_approval_with(|p| {
            p.check_runs = runs;
            p.statuses = statuses;
        })
        .await;
        assert_refused_as_not_green(&rig, &d, what);
    }
}

// Guard (the merged engine passed it): strictness must not refuse real greens.
#[tokio::test(flavor = "multi_thread")]
async fn auto_approves_when_every_run_and_status_is_a_success_and_there_is_at_least_one() {
    let cases: Vec<(&str, Vec<Value>, Vec<Value>)> = vec![
        ("runs only", vec![passing_run(), passing_run()], vec![]),
        ("a status only", vec![], green_statuses()),
        ("runs and a status", green_runs(), green_statuses()),
        (
            "exactly one full page of runs",
            runs_of(100, "success"),
            vec![],
        ),
    ];
    for (what, runs, statuses) in cases {
        let (rig, d) = auto_approval_with(|p| {
            p.check_runs = runs;
            p.statuses = statuses;
        })
        .await;
        assert_eq!(rig.fake.posts().len(), 1, "{what}: posted");
        assert_eq!(rig.get(&d.id).state, DecisionState::Posted, "{what}");
        rig.fake.verify();
    }
}

// Merged: read one page of 100 runs and never asked for the second.
#[tokio::test(flavor = "multi_thread")]
async fn auto_reads_check_runs_page_by_page_and_approves_101_successes() {
    let (rig, d) = auto_approval_with(|p| p.check_runs = runs_of(101, "success")).await;
    assert_eq!(rig.get(&d.id).state, DecisionState::Posted);
    assert_eq!(rig.fake.posts().len(), 1);
    let pages = check_run_pages(&rig.fake);
    assert!(
        pages.contains(&1) && pages.contains(&2),
        "pages read: {pages:?}"
    );
    for r in rig
        .fake
        .requests()
        .iter()
        .filter(|r| r.path.ends_with("/check-runs"))
    {
        assert!(
            r.query.split('&').any(|kv| kv == "per_page=100"),
            "per_page=100: {}",
            r.query
        );
    }
    rig.fake.verify();
}

// Merged: a failing 101st run was never read, so CI looked green.
#[tokio::test(flavor = "multi_thread")]
async fn auto_refuses_when_the_101st_check_run_failed() {
    let (rig, d) = auto_approval_with(|p| {
        let mut runs = runs_of(100, "success");
        runs.extend(runs_of(1, "failure"));
        p.check_runs = runs;
    })
    .await;
    assert_refused_as_not_green(&rig, &d, "a failure on page 2");
}

// Merged: read the first page only, all green, and posted.
#[tokio::test(flavor = "multi_thread")]
async fn auto_refuses_when_there_are_more_than_500_check_runs() {
    let (rig, d) = auto_approval_with(|p| p.check_runs = runs_of(501, "success")).await;
    assert_refused_as_not_green(&rig, &d, "501 runs");
    let pages = check_run_pages(&rig.fake);
    assert!(
        pages.iter().all(|p| *p <= 5),
        "at most five pages are read: {pages:?}"
    );
}

// Merged: ignored `total_count`.
#[tokio::test(flavor = "multi_thread")]
async fn auto_refuses_when_check_runs_claim_more_than_500_in_total() {
    let (rig, d) = auto_approval_with(|p| {
        p.check_runs = vec![passing_run()];
        p.check_runs_total = Some(501);
    })
    .await;
    assert_refused_as_not_green(&rig, &d, "total_count 501");
}

// Merged: ignored the combined status's `total_count`, so a status it could
// not see counted as absent.
#[tokio::test(flavor = "multi_thread")]
async fn auto_refuses_when_the_combined_status_has_more_statuses_than_it_returned() {
    let (rig, d) = auto_approval_with(|p| {
        p.statuses = green_statuses();
        p.statuses_total = Some(2);
    })
    .await;
    assert_refused_as_not_green(&rig, &d, "total_count 2 with one status listed");
}

// ── 4: the head is read again immediately before the gate and the POST ───────

// Merged: the head was read once, at the start; a push after that was posted over.
#[tokio::test(flavor = "multi_thread")]
async fn auto_does_not_post_when_the_head_moves_while_ci_is_read() {
    let rig = Rig::armed().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    rig.fake
        .edit(REPO, 7, |p| p.move_head_on_check_runs = Some(head('b')));
    let d = rig.propose(approve(pr(7, &h)));

    assert_eq!(
        rig.engine.answer_auto(&d.id, GRANT),
        AutoAnswerResult::Accepted(Answer::Approve)
    );
    rig.settle().await;

    assert!(rig.fake.posts().is_empty(), "no POST on a moved head");
    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::NotPosted);
    assert_eq!(reason(&after), Some(NotPosted::HeadMoved));
    assert!(
        rig.gate.calls().is_empty(),
        "the gate is never asked about a head that moved"
    );
    assert!(rig.approvals().is_empty());
    rig.fake.verify();
}

// Merged: a head that moved while the reviews were read was posted over.
#[tokio::test(flavor = "multi_thread")]
async fn a_persons_answer_is_not_posted_when_the_head_moves_while_the_reviews_are_read() {
    let rig = Rig::new().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    rig.fake
        .edit(REPO, 7, |p| p.move_head_on_reviews = Some(head('b')));
    let d = rig.propose(approve(pr(7, &h)));

    rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
    rig.settle().await;

    assert!(rig.fake.posts().is_empty(), "no POST on a moved head");
    let after = rig.get(&d.id);
    assert_eq!(after.state, DecisionState::NotPosted);
    assert_eq!(reason(&after), Some(NotPosted::HeadMoved));
    assert!(rig.approvals().is_empty());
    rig.fake.verify();
}

// Merged: one pull read, no second one before the gate and the POST.
#[tokio::test(flavor = "multi_thread")]
async fn the_pull_is_read_again_after_the_reviews_and_right_before_the_gate_and_the_post() {
    let pull = "GET /repos/acme/web/pulls/7".to_string();
    let reviews = format!("GET {}", reviews_path(7));
    let post = format!("POST {}", reviews_path(7));

    // A person's answer.
    let rig = Rig::new().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    let d = rig.propose(approve(pr(7, &h)));
    rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
    rig.settle().await;
    assert_eq!(
        rig.fake.sequence(),
        vec![pull.clone(), reviews.clone(), pull.clone(), post.clone()],
        "pull, reviews, pull again, POST"
    );
    rig.fake.verify();

    // Auto's approval.
    let rig = Rig::armed().await;
    rig.fake.add_pr(REPO, 7, &h, "alice");
    let d = rig.propose(approve(pr(7, &h)));
    rig.engine.answer_auto(&d.id, GRANT);
    rig.settle().await;
    assert_eq!(
        rig.fake.sequence(),
        vec![
            pull.clone(),
            format!("GET /repos/acme/web/commits/{h}/check-runs"),
            format!("GET /repos/acme/web/commits/{h}/status"),
            reviews,
            pull,
            post,
        ],
        "pull, check runs, status, reviews, pull again, gate, POST"
    );
    let calls = rig.gate.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].1,
        rig.fake.count() - 1,
        "the very next request after the gate is the POST, and it is the last"
    );
    rig.fake.verify();
}

// ── 6: the operator's login is pinned and re-checked on every attempt ────────

// Merged: the login was read once and cached, so a token that now belongs to
// someone else kept posting as them.
#[tokio::test(flavor = "multi_thread")]
async fn a_persons_answer_is_refused_when_the_token_belongs_to_a_different_login() {
    let rig = Rig::new().await;
    let h = head('a');
    for n in [7, 8] {
        rig.fake.add_pr(REPO, n, &h, "alice");
    }
    let first = rig.propose(approve(pr(7, &h)));
    let second = rig.propose(approve(pr(8, &h)));
    assert_eq!(rig.fake.count_of("GET", "/user"), 0);

    rig.engine.answer(&first.id, Answer::Approve, mac(MAC_NAME));
    rig.settle().await;
    assert_eq!(rig.get(&first.id).state, DecisionState::Posted);
    assert_eq!(
        rig.fake.count_of("GET", "/user"),
        1,
        "the login is resolved once per attempt"
    );

    rig.fake.set_login("someone-else");
    rig.engine
        .answer(&second.id, Answer::Approve, mac(MAC_NAME));
    rig.settle().await;
    assert_eq!(
        rig.fake.posts().len(),
        1,
        "no second POST under another login"
    );
    let refused = rig.get(&second.id);
    assert_reoffered(&second, &refused);
    assert_eq!(reason(&refused), Some(NotPosted::IdentityChanged));
    assert_eq!(rig.fake.count_of("GET", "/user"), 2, "one read per attempt");

    // The first login is the pinned one: when the token is back to it, the
    // re-offered decision posts.
    rig.fake.set_login(ME);
    assert_eq!(
        rig.engine
            .answer(&second.id, Answer::Approve, mac(MAC_NAME)),
        AnswerResult::Accepted
    );
    rig.settle().await;
    assert_eq!(rig.get(&second.id).state, DecisionState::Posted);
    assert_eq!(rig.fake.posts().len(), 2);
    assert_eq!(rig.fake.count_of("GET", "/user"), 3);
    rig.fake.verify();
}

// Merged: as above, for auto.
#[tokio::test(flavor = "multi_thread")]
async fn an_auto_answer_is_refused_when_the_token_belongs_to_a_different_login() {
    let rig = Rig::armed().await;
    let h = head('a');
    for n in [7, 8] {
        rig.fake.add_pr(REPO, n, &h, "alice");
    }
    let first = rig.propose(approve(pr(7, &h)));
    let second = rig.propose(approve(pr(8, &h)));

    rig.engine.answer_auto(&first.id, GRANT);
    rig.settle().await;
    assert_eq!(rig.get(&first.id).state, DecisionState::Posted);
    assert_eq!(rig.fake.count_of("GET", "/user"), 1);

    rig.fake.set_login("someone-else");
    assert_eq!(
        rig.engine.answer_auto(&second.id, GRANT),
        AutoAnswerResult::Accepted(Answer::Approve)
    );
    rig.settle().await;
    assert_eq!(
        rig.fake.posts().len(),
        1,
        "no second POST under another login"
    );
    let refused = rig.get(&second.id);
    assert_reoffered(&second, &refused);
    assert_eq!(refused.auto_skip, Some(AutoSkip::IdentityChanged));
    assert_eq!(rig.fake.count_of("GET", "/user"), 2, "one read per attempt");
    assert_eq!(
        rig.gate.calls().len(),
        1,
        "the gate is not asked about a refused attempt"
    );
    rig.fake.verify();
}

// Merged: reconcile used the cached login, found the review made by the
// original login and ended the decision `posted`.
#[tokio::test(flavor = "multi_thread")]
async fn a_reconcile_under_a_different_login_does_not_end_the_decision_posted() {
    let rig = Rig::new().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    rig.fake.script_posts(vec![PostReply::Created]);
    let d = rig.propose(approve(pr(7, &h)));
    rig.engine.inject_crash_after_post();
    rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
    rig.settle().await;
    assert_eq!(rig.fake.posts().len(), 1);
    assert_eq!(rig.get(&d.id).state, DecisionState::Posting, "outcome lost");

    // The same engine (it has pinned ME), a token that now says otherwise.
    rig.fake.set_login("someone-else");
    rig.engine.reconcile_on_start(Duration::from_secs(5)).await;
    rig.settle().await;

    let after = rig.get(&d.id);
    assert_ne!(
        after.state,
        DecisionState::Posted,
        "an unverifiable identity proves nothing"
    );
    assert!(
        after
            .outcome
            .as_ref()
            .is_none_or(|o| o.review_ids.is_empty()),
        "no review is attributed to the operator"
    );
    assert_eq!(rig.fake.posts().len(), 1, "never re-posted");
    rig.fake.verify();
}

// ── auto never reviews a head the operator already reviewed ──────────────────

/// GitHub's list is the authority: any own review on the head stops auto,
/// however old and whatever became of it. A person's answer keeps the narrower
/// rule (only a review since the decision).
#[tokio::test(flavor = "multi_thread")]
async fn auto_never_posts_over_an_own_review_on_the_head_whatever_its_state_or_date() {
    /// What, the commit GitHub names, seconds from the decision it was
    /// submitted (`None`: never), its state.
    type Case = (&'static str, Option<char>, Option<i64>, &'static str);
    const OLD: i64 = -3 * 24 * 3600;
    let cases: [Case; 7] = [
        ("an old approval", Some('a'), Some(OLD), "APPROVED"),
        (
            "old changes requested",
            Some('a'),
            Some(OLD),
            "CHANGES_REQUESTED",
        ),
        ("an old comment", Some('a'), Some(OLD), "COMMENTED"),
        ("a dismissed review", Some('a'), Some(OLD), "DISMISSED"),
        ("a pending review", Some('a'), None, "PENDING"),
        ("no commit named", None, Some(OLD), "APPROVED"),
        (
            "an approval since the decision",
            Some('a'),
            Some(2),
            "APPROVED",
        ),
    ];
    for (what, commit, at, state) in cases {
        let rig = Rig::armed().await;
        let h = head('a');
        rig.fake.add_pr(REPO, 7, &h, "alice");
        let d = rig.propose(approve(pr(7, &h)));
        let row = json!({
            "id": 100,
            "user": {"login": ME},
            "commit_id": commit.map(head),
            "submitted_at": at.map(|s| github_time(secs_after(&d, s))),
            "state": state,
            "body": "",
        });
        rig.fake.edit(REPO, 7, |p| p.reviews.push(row));
        let mut events = rig.store.subscribe_events();

        assert_eq!(
            rig.engine.answer_auto(&d.id, GRANT),
            AutoAnswerResult::Accepted(Answer::Approve),
            "{what}"
        );
        rig.settle().await;

        assert!(rig.fake.posts().is_empty(), "{what}: posted over it");
        let after = rig.get(&d.id);
        assert_reoffered(&d, &after);
        assert_eq!(after.auto_skip, Some(AutoSkip::AlreadyReviewed), "{what}");
        assert!(rig.approvals().is_empty(), "{what}");
        let evs = drain(&mut events);
        assert_eq!(evs.len(), 1, "{what}");
        assert_eq!(evs[0].per_pr[0].result, PrResult::AnsweredOnGithub);

        assert_eq!(
            rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME)),
            AnswerResult::Accepted,
            "{what}: a person can still answer"
        );
        rig.settle().await;
        let want = match (commit, at) {
            (Some(_), Some(s)) if s > 0 => DecisionState::AnsweredOnGithub,
            _ => DecisionState::Posted,
        };
        assert_eq!(rig.get(&d.id).state, want, "{what}: a person's answer");
        rig.fake.verify();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn anothers_review_or_an_own_one_on_another_head_does_not_stop_auto() {
    let rig = Rig::armed().await;
    let h = head('a');
    rig.fake.add_pr(REPO, 7, &h, "alice");
    let d = rig.propose(approve(pr(7, &h)));
    let before = secs_after(&d, -3600);
    rig.fake
        .add_review(REPO, 7, "bob", &h, before, "CHANGES_REQUESTED");
    rig.fake
        .add_review(REPO, 7, ME, &head('0'), before, "APPROVED");
    rig.fake.edit(REPO, 7, |p| {
        p.reviews.push(json!({
            "id": 300, "user": {"login": "bob"}, "commit_id": null,
            "submitted_at": null, "state": "PENDING", "body": "",
        }))
    });

    rig.engine.answer_auto(&d.id, GRANT);
    rig.settle().await;

    assert_eq!(rig.fake.posts().len(), 1);
    assert_eq!(rig.get(&d.id).state, DecisionState::Posted);
    rig.fake.verify();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_auto_batch_skips_only_the_members_the_operator_already_reviewed() {
    let heads = ['a', 'b', 'c'];
    for reviewed in [vec![1u64], vec![2], vec![3], vec![1, 2, 3]] {
        let what = format!("reviewed {reviewed:?}");
        let rig = Rig::armed().await;
        for (n, c) in (1u64..).zip(heads) {
            rig.fake.add_pr(REPO, n, &head(c), "dependabot[bot]");
        }
        let d = rig.propose(batch(
            (1u64..).zip(heads).map(|(n, c)| pr(n, &head(c))).collect(),
        ));
        for &n in &reviewed {
            let at = secs_after(&d, -24 * 3600);
            let on = head(heads[n as usize - 1]);
            rig.fake.add_review(REPO, n, ME, &on, at, "APPROVED");
        }

        rig.engine.answer_auto(&d.id, GRANT);
        rig.settle().await;

        let posted: Vec<String> = rig.fake.posts().iter().map(|r| r.path.clone()).collect();
        let want: Vec<String> = (1..=3)
            .filter(|n| !reviewed.contains(n))
            .map(reviews_path)
            .collect();
        assert_eq!(posted, want, "{what}");
        let after = rig.get(&d.id);
        if reviewed.len() == 3 {
            assert_reoffered(&d, &after);
            assert_eq!(after.auto_skip, Some(AutoSkip::AlreadyReviewed), "{what}");
        } else {
            assert_eq!(after.state, DecisionState::Posted, "{what}");
            let o = after.outcome.unwrap();
            let per_pr: Vec<(u64, PrResult)> = (1..=3)
                .map(|n| {
                    let result = if reviewed.contains(&n) {
                        PrResult::AnsweredOnGithub
                    } else {
                        PrResult::Posted
                    };
                    (n, result)
                })
                .collect();
            assert_eq!(o.per_pr, per_pr, "{what}");
            assert_eq!(o.review_ids, rig.fake.created(), "{what}");
        }
        rig.fake.verify();
    }
}

// ── auto never posts twice for a head, whatever GitHub's list shows ──────────

/// How this daemon came to have posted (or may have posted) a review for PR 7
/// at `head('a')`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Earlier {
    Auto,
    Person,
    /// A batch whose other member was refused.
    BatchThatEndedNotPosted,
    /// The POST's answer was lost with the daemon.
    OutcomeUnknown,
}

/// A rig holding that record; GitHub's list does not show the review.
async fn posted_before(how: Earlier) -> (Rig, PerriDecision) {
    let mut rig = Rig::armed().await;
    let (a, b) = (head('a'), head('b'));
    rig.fake.add_pr(REPO, 7, &a, "alice");
    rig.fake.add_pr(REPO, 8, &b, "alice");
    rig.fake.script_posts(vec![PostReply::CreatedSilently]);
    let d = if how == Earlier::BatchThatEndedNotPosted {
        rig.fake.script_posts(vec![PostReply::Status(422, vec![])]);
        rig.propose(batch(vec![pr(7, &a), pr(8, &b)]))
    } else {
        rig.propose(approve(pr(7, &a)))
    };
    if how == Earlier::OutcomeUnknown {
        rig.engine.inject_crash_after_post();
    }
    if how == Earlier::Auto || how == Earlier::OutcomeUnknown {
        rig.engine.answer_auto(&d.id, GRANT);
    } else {
        rig.engine.answer(&d.id, Answer::Approve, mac(MAC_NAME));
    }
    rig.settle().await;
    if how == Earlier::OutcomeUnknown {
        rig.restart();
        rig.engine.reconcile_on_start(Duration::from_secs(5)).await;
        rig.settle().await;
    }
    let after = rig.get(&d.id);
    let want = match how {
        Earlier::Auto | Earlier::Person => (DecisionState::Posted, None),
        Earlier::BatchThatEndedNotPosted => {
            (DecisionState::NotPosted, Some(NotPosted::GithubRefused))
        }
        Earlier::OutcomeUnknown => (DecisionState::NotPosted, Some(NotPosted::OutcomeUnknown)),
    };
    assert_eq!((after.state, reason(&after)), want, "{how:?}: the set-up");
    (rig, after)
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_refuses_a_head_this_daemon_already_posted_a_review_for() {
    for how in [
        Earlier::Auto,
        Earlier::Person,
        Earlier::BatchThatEndedNotPosted,
        Earlier::OutcomeUnknown,
    ] {
        let (rig, _) = posted_before(how).await;
        let posts = rig.fake.posts().len();
        let again = rig.propose(approve(pr(7, &head('a'))));
        assert_eq!(
            rig.engine.answer_auto(&again.id, GRANT),
            AutoAnswerResult::Skipped(AutoSkip::AlreadyReviewed),
            "{how:?}"
        );
        rig.settle().await;
        assert_eq!(rig.fake.posts().len(), posts, "{how:?}");
        let now = rig.get(&again.id);
        assert_eq!(
            (now.state, now.answered),
            (DecisionState::Open, None),
            "{how:?}: still a person's to answer"
        );

        rig.engine.answer(&again.id, Answer::Approve, mac(MAC_NAME));
        rig.settle().await;
        assert_eq!(rig.fake.posts().len(), posts + 1, "{how:?}: a person's");
        assert_eq!(rig.get(&again.id).state, DecisionState::Posted, "{how:?}");

        // A new head is not affected.
        let pushed = head('c');
        rig.fake.edit(REPO, 7, |p| p.head = pushed.clone());
        let d = rig.propose(approve(pr(7, &pushed)));
        assert_eq!(
            rig.engine.answer_auto(&d.id, GRANT),
            AutoAnswerResult::Accepted(Answer::Approve),
            "{how:?}: a new head"
        );
        rig.settle().await;
        assert_eq!(rig.get(&d.id).state, DecisionState::Posted, "{how:?}");
        rig.fake.verify();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_refuses_a_batch_holding_a_head_this_daemon_already_posted() {
    let (rig, _) = posted_before(Earlier::Auto).await;
    rig.fake.add_pr(REPO, 9, &head('d'), "alice");
    let d = rig.propose(batch(vec![pr(7, &head('a')), pr(9, &head('d'))]));
    assert_eq!(
        rig.engine.answer_auto(&d.id, GRANT),
        AutoAnswerResult::Skipped(AutoSkip::AlreadyReviewed)
    );
    rig.settle().await;
    assert_eq!(rig.fake.posts().len(), 1);
    rig.fake.verify();
}

/// A guard against refusing too much: member 8 was tried and nothing was
/// created for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_member_that_was_not_posted_is_not_held_against_auto() {
    let (rig, _) = posted_before(Earlier::BatchThatEndedNotPosted).await;
    let d = rig.propose(approve(pr(8, &head('b'))));
    assert_eq!(
        rig.engine.answer_auto(&d.id, GRANT),
        AutoAnswerResult::Accepted(Answer::Approve)
    );
    rig.settle().await;
    assert_eq!(rig.get(&d.id).state, DecisionState::Posted);
    rig.fake.verify();
}
