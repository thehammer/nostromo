//! Perri's **auto mode** on one Mac, against a fake GitHub (`wiremock`): a
//! standing, revocable permission, off by default, to post her recommendation
//! with nobody answering each PR.
//!
//! The parts are wired in `nostromd`'s own order (the permission, the engine
//! whose gate it is, the queue, the start-up reconcile, the runner), over a
//! temp dir. What is asserted is what the outside sees: the review POSTs GitHub
//! got, the decision's record, the state, the audit file and the Device
//! activity log.
//!
//! * The fake answers only the routes an auto post may use. Any other (a merge,
//!   GraphQL, another write) fails the test when the world drops, and so does a
//!   request to any other host: every request is counted at the fake.
//! * The clock auto mode reads is this file's own: it stands still unless a
//!   test moves it, and starts 20 days ago, so ten days of re-confirming pass
//!   while a decision (stamped by the real clock) is still "proposed since".
//!   Nothing depends on the hour or the date.
//! * "Nothing was posted" is asserted after [`World::quiet`], and wherever it
//!   can be, again after a later decision was posted: the runner takes them in
//!   order, so the earlier one was considered by then.
//!
//! The numbers in the section heads are the plan's cases.

#![allow(dead_code, clippy::result_large_err)]

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use chrono::Utc;
use nostromo::data::perri_decisions::digest::review_digest;
use nostromo::data::perri_decisions::post::{mac, post_body, EngineConfig, TokenSource};
use nostromo::data::perri_decisions::store::NewDecision;
use nostromo::data::perri_decisions::{
    auto_answer, review_for, Answer, AnswerResult, AnsweredByKind, AutoGate, AutoSkip, BatchLabel,
    Confidence, DecisionKind, DecisionPr, DecisionState, DecisionStore, Engine, FindingCounts,
    InlineComment, PerriDecision, Recommendation, ReviewDraft, ReviewEvent, Side,
};
use nostromo::data::perri_queue::{CiState, PrQueueItem, PrQueueSnapshot};
use nostromo::ipc::act::activity_log::ActivityLog;
use nostromo::ipc::act::{ActivityEntry, ActivityKind};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg, FEATURE_PERRI_AUTO};
use nostromo::perri_auto::runner::ArmError;
use nostromo::perri_auto::store::Outcome;
use nostromo::perri_auto::text::auto_text_ok;
use nostromo::perri_auto::{
    scope_digest, AutoSetError, AutoState, AutoStatus, By, ByKind, Clock, HostEgress, Lapse,
    PerriAuto, PerriAutoDeps, Trip, AUTO_RULES_VERSION,
};
use serde_json::{json, Value};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// The token's own login on the fake.
const ME: &str = "operator-login";
const HOST: &str = "mac-b";
const CRED: &str = "fake-perri-auto-credential";
const REPO: &str = "owner/repo";
const OTHER_REPO: &str = "octocat/tools";

const HOUR: i64 = 3600 * 1000;
const DAY: i64 = 24 * HOUR;

fn head(c: char) -> String {
    c.to_string().repeat(40)
}

// ═════════════════════════════════════════════════════════════════════════════
// the clock
// ═════════════════════════════════════════════════════════════════════════════

struct TestClock(AtomicI64);

impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

impl TestClock {
    fn set(&self, ms: i64) {
        self.0.store(ms, Ordering::SeqCst);
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// the fake GitHub
// ═════════════════════════════════════════════════════════════════════════════

type Headers = Vec<(&'static str, &'static str)>;

/// An answer that is not the ordinary one.
#[derive(Clone, Debug)]
struct Say {
    status: u16,
    headers: Headers,
    message: &'static str,
}

fn say(status: u16, headers: Headers, message: &'static str) -> Say {
    Say {
        status,
        headers,
        message,
    }
}

impl Say {
    fn response(&self) -> ResponseTemplate {
        let mut t = ResponseTemplate::new(self.status)
            .set_body_json(json!({"message": self.message, "documentation_url": "x"}));
        for (k, v) in &self.headers {
            t = t.insert_header(*k, *v);
        }
        t
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Checks {
    Green,
    Pending,
    Red,
}

#[derive(Clone, Debug)]
struct FakePr {
    head: String,
    open: bool,
    author: String,
    user_type: &'static str,
    association: &'static str,
    checks: Checks,
    reviews: Vec<Value>,
    /// How the next review POSTs are answered (then: created).
    posts: VecDeque<Say>,
    /// How the next reads of the pull are answered (then: the pull).
    pulls: VecDeque<Say>,
    /// How the check runs are answered, when not ordinarily.
    check_runs: Option<Say>,
    /// Once a review was POSTed, the reviews list answers this status.
    dark_after_post: Option<u16>,
    /// A review POST is answered 200 but is never in the reviews list.
    silent: bool,
    posted: bool,
}

impl Default for FakePr {
    fn default() -> Self {
        FakePr {
            head: head('a'),
            open: true,
            author: "octocat".into(),
            user_type: "User",
            association: "MEMBER",
            checks: Checks::Green,
            reviews: vec![],
            posts: VecDeque::new(),
            pulls: VecDeque::new(),
            check_runs: None,
            dark_after_post: None,
            silent: false,
            posted: false,
        }
    }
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

/// A moment in a post at which a test acts, before GitHub answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum At {
    /// The operator's reviews are read: the decision is answered, and its POST
    /// is still to come.
    BeforeThePost,
    /// GitHub has the POST and has not answered yet.
    DuringThePost,
}

type Hook = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct GhState {
    prs: HashMap<(String, u64), FakePr>,
    requests: Vec<Rec>,
    unexpected: Vec<String>,
    next_id: u64,
    login: String,
    hooks: Vec<(At, Hook)>,
}

#[derive(Clone)]
struct Gh {
    state: Arc<Mutex<GhState>>,
}

struct Responder(Gh);

impl Respond for Responder {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let method = req.method.as_str().to_string();
        let path = req.url.path().to_string();
        let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        let at = match (method.as_str(), segs.as_slice()) {
            ("GET", ["repos", _, _, "pulls", _, "reviews"]) => Some(At::BeforeThePost),
            ("POST", ["repos", _, _, "pulls", _, "reviews"]) => Some(At::DuringThePost),
            _ => None,
        };
        // Run with nothing locked: the hook may ask anything of this fake.
        let hook = at.and_then(|at| {
            let mut st = self.0.lock();
            let i = st.hooks.iter().position(|(h, _)| *h == at)?;
            Some(st.hooks.remove(i).1)
        });
        if let Some(hook) = hook {
            hook();
        }
        let mut st = self.0.lock();
        st.requests.push(Rec {
            method: method.clone(),
            path: path.clone(),
            body: req.body.clone(),
        });
        answer(&mut st, req, &method, &segs)
    }
}

fn answer(st: &mut GhState, req: &Request, method: &str, segs: &[&str]) -> ResponseTemplate {
    let ok = |v: Value| ResponseTemplate::new(200).set_body_json(v);
    let me = st.login.clone();
    if (method, segs) == ("GET", &["user"][..]) {
        return ok(json!({"login": me, "id": 1, "type": "User"}));
    }
    let not_found = || say(404, vec![], "Not Found").response();
    match (method, segs) {
        ("GET", ["repos", o, n, "commits", sha, what @ ("check-runs" | "status")]) => {
            let repo = format!("{o}/{n}");
            let pr = st
                .prs
                .iter()
                .find(|((r, _), p)| *r == repo && p.head == *sha)
                .map(|(_, p)| p.clone())
                .unwrap_or_default();
            if *what == "status" {
                return ok(json!({"state": "success", "total_count": 0, "statuses": []}));
            }
            if let Some(s) = &pr.check_runs {
                return s.response();
            }
            let run = match pr.checks {
                Checks::Green => {
                    json!({"name": "ci", "status": "completed", "conclusion": "success"})
                }
                Checks::Pending => json!({"name": "ci", "status": "in_progress"}),
                Checks::Red => {
                    json!({"name": "ci", "status": "completed", "conclusion": "failure"})
                }
            };
            ok(json!({"total_count": 1, "check_runs": [run]}))
        }
        (_, ["repos", o, n, "pulls", num, rest @ ..])
            if (method == "GET" && matches!(rest, [] | ["reviews"]))
                || (method == "POST" && rest == ["reviews"]) =>
        {
            let key = (format!("{o}/{n}"), num.parse().unwrap_or(0));
            st.next_id += 1;
            let id = 9000 + st.next_id;
            let Some(p) = st.prs.get_mut(&key) else {
                return not_found();
            };
            if method == "GET" && rest.is_empty() {
                if let Some(s) = p.pulls.pop_front() {
                    return s.response();
                }
                return ok(json!({
                    "number": key.1,
                    "state": if p.open { "open" } else { "closed" },
                    "merged": false,
                    "title": "t", "body": "b",
                    "head": {"sha": p.head, "ref": "feature"}, "base": {"ref": "main"},
                    "user": {"login": p.author, "type": p.user_type},
                    "author_association": p.association,
                }));
            }
            if method == "GET" {
                if let Some(code) = p.dark_after_post.filter(|_| p.posted) {
                    return ResponseTemplate::new(code);
                }
                return ok(Value::Array(p.reviews.clone()));
            }
            p.posted = true;
            if let Some(s) = p.posts.pop_front() {
                return s.response();
            }
            let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
            let state = match body["event"].as_str() {
                Some("REQUEST_CHANGES") => "CHANGES_REQUESTED",
                _ => "APPROVED",
            };
            if !p.silent {
                p.reviews.push(json!({
                    "id": id, "user": {"login": me}, "commit_id": body["commit_id"],
                    "submitted_at": Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
                    "state": state, "body": body["body"],
                }));
            }
            ok(json!({"id": id, "state": state}))
        }
        _ => {
            st.unexpected.push(format!("{method} /{}", segs.join("/")));
            ResponseTemplate::new(418)
        }
    }
}

impl Gh {
    async fn start() -> (MockServer, Gh) {
        let gh = Gh {
            state: Arc::new(Mutex::new(GhState {
                login: ME.into(),
                ..GhState::default()
            })),
        };
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(Responder(gh.clone()))
            .mount(&server)
            .await;
        (server, gh)
    }

    fn lock(&self) -> MutexGuard<'_, GhState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_login(&self, login: &str) {
        self.lock().login = login.into();
    }

    fn on(&self, at: At, hook: impl FnOnce() + Send + 'static) {
        self.lock().hooks.push((at, Box::new(hook)));
    }

    fn edit(&self, repo: &str, n: u64, f: impl FnOnce(&mut FakePr)) {
        f(self.lock().prs.get_mut(&(repo.to_string(), n)).unwrap());
    }

    fn posts(&self) -> Vec<Rec> {
        self.lock()
            .requests
            .iter()
            .filter(|r| r.method == "POST")
            .cloned()
            .collect()
    }

    fn posts_to(&self, repo: &str, n: u64) -> Vec<Rec> {
        let path = format!("/repos/{repo}/pulls/{n}/reviews");
        self.posts()
            .into_iter()
            .filter(|r| r.path == path)
            .collect()
    }

    /// Requests about a PR of `repo` (none: GitHub was never asked about it).
    fn asked_about(&self, repo: &str) -> usize {
        self.lock()
            .requests
            .iter()
            .filter(|r| r.path.starts_with(&format!("/repos/{repo}/")))
            .count()
    }

    fn verify(&self) {
        let st = self.lock();
        assert!(
            st.unexpected.is_empty(),
            "requests to routes auto mode must never use: {:?}",
            st.unexpected
        );
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// the Mac
// ═════════════════════════════════════════════════════════════════════════════

#[derive(Clone)]
struct Cfg {
    egress: HostEgress,
    perri_enabled: bool,
    rules: u32,
}

impl Default for Cfg {
    fn default() -> Self {
        Cfg {
            egress: HostEgress::Standalone,
            perri_enabled: true,
            rules: AUTO_RULES_VERSION,
        }
    }
}

/// What one life of the daemon holds.
struct Daemon {
    store: Arc<DecisionStore>,
    engine: Arc<Engine>,
    auto: Arc<PerriAuto>,
    log: Arc<ActivityLog>,
    queue: tokio::sync::watch::Sender<Option<PrQueueSnapshot>>,
    /// `None` once the daemon stopped.
    task: Option<tokio::task::JoinHandle<()>>,
}

struct World {
    _server: MockServer,
    uri: String,
    gh: Gh,
    dir: tempfile::TempDir,
    clock: Arc<TestClock>,
    cfg: Cfg,
    d: Daemon,
}

impl Drop for World {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.gh.verify();
        }
    }
}

impl std::ops::Deref for World {
    type Target = Daemon;
    fn deref(&self) -> &Daemon {
        &self.d
    }
}

/// Built and started in `nostromd`'s order. The runner is spawned and has not
/// run yet when this returns.
async fn boot(uri: &str, dir: &std::path::Path, clock: &Arc<TestClock>, cfg: &Cfg) -> Daemon {
    let mut d = assemble(uri, dir, clock, cfg).await;
    d.start();
    d
}

impl Daemon {
    fn start(&mut self) {
        self.task = Some(self.auto.spawn().expect("the runner starts once"));
    }
}

/// [`boot`] without the runner: everything wired, nothing following the engine.
async fn assemble(uri: &str, dir: &std::path::Path, clock: &Arc<TestClock>, cfg: &Cfg) -> Daemon {
    let root = dir.join("state");
    std::fs::create_dir_all(&root).unwrap();
    let store = Arc::new(DecisionStore::open(&root, HOST));
    let token: TokenSource = Arc::new(|| Some(CRED.to_string()));
    let mut ec = EngineConfig::new(uri.to_string(), token, None);
    ec.reconcile_retry = Duration::from_millis(50);
    ec.reconcile_attempts = 3;
    let deps = PerriAutoDeps {
        state_root: root.clone(),
        host: HOST.into(),
        egress: cfg.egress,
        perri_enabled: cfg.perri_enabled,
        clock: Arc::clone(clock) as Arc<dyn Clock>,
    };
    let log = Arc::new(ActivityLog::open(dir.join("device-activity.jsonl")));
    let auto = if cfg.rules == AUTO_RULES_VERSION {
        PerriAuto::open(deps)
    } else {
        PerriAuto::open_with_rules(deps, cfg.rules)
    };
    auto.attach_activity(Arc::clone(&log));
    ec.gate = Arc::clone(&auto) as Arc<dyn AutoGate>;
    let engine = Engine::new(Arc::clone(&store), ec);
    auto.attach_engine(&engine);
    let (queue, rx) = tokio::sync::watch::channel(None);
    auto.attach_queue(rx);
    engine.reconcile_on_start(Duration::from_secs(10)).await;
    Daemon {
        store,
        engine,
        auto,
        log,
        queue,
        task: None,
    }
}

async fn eventually(what: &str, mut cond: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !cond() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timed out waiting for: {what}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

impl World {
    async fn with(cfg: Cfg) -> World {
        install_log_capture();
        let (server, gh) = Gh::start().await;
        let uri = server.uri();
        let dir = tempfile::tempdir().unwrap();
        let start = Utc::now().timestamp_millis() - 20 * DAY;
        let clock = Arc::new(TestClock(AtomicI64::new(start)));
        let d = boot(&uri, dir.path(), &clock, &cfg).await;
        let w = World {
            _server: server,
            uri,
            gh,
            dir,
            clock,
            cfg,
            d,
        };
        w.knows_its_login().await;
        w
    }

    /// Auto mode as it is out of the box.
    async fn new() -> World {
        Self::with(Cfg::default()).await
    }

    /// Turned on at the Mac.
    async fn on() -> World {
        let w = Self::new().await;
        w.arm();
        w
    }

    async fn knows_its_login(&self) {
        eventually("the daemon to know its GitHub login", || {
            !self.auto.state().account.is_empty()
        })
        .await;
    }

    /// The daemon stops: nothing considers a decision any more.
    async fn stop(&mut self) {
        if let Some(task) = self.d.task.take() {
            task.abort();
            let _ = task.await;
        }
    }

    /// The daemon stops and starts again over the same files. The new runner
    /// has not run when this returns.
    async fn restart_cold(&mut self) {
        self.engine.idle().await;
        self.stop().await;
        self.d = boot(&self.uri, self.dir.path(), &self.clock, &self.cfg).await;
    }

    async fn restart(&mut self) {
        self.restart_cold().await;
        self.knows_its_login().await;
        self.quiet().await;
    }

    /// Give everything that could happen the time to happen.
    async fn quiet(&self) {
        for _ in 0..2 {
            tokio::time::sleep(Duration::from_millis(60)).await;
            self.engine.idle().await;
        }
    }

    /// Time passes. tokio's clock jumps past the service's longest sleep, so it
    /// looks at its deadlines; nothing here waits for real.
    async fn pass(&self, ms: i64) {
        self.quiet().await;
        self.clock.0.fetch_add(ms, Ordering::SeqCst);
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(61)).await;
        tokio::time::resume();
        self.quiet().await;
    }

    fn state_file(&self) -> PathBuf {
        self.dir.path().join("state").join("perri-auto.json")
    }

    fn audit_file(&self) -> PathBuf {
        self.dir.path().join("state").join("perri-auto-audit.jsonl")
    }

    // ── auto mode ─────────────────────────────────────────────────────────────

    fn digest(&self) -> String {
        scope_digest(self.cfg.rules)
    }

    fn arm(&self) {
        self.auto
            .arm(By::mac(HOST), &self.digest())
            .expect("turned on at the Mac");
    }

    fn keep_on(&self) {
        self.auto
            .reconfirm(By::mac(HOST), &self.digest())
            .expect("kept on at the Mac");
    }

    fn state(&self) -> AutoState {
        self.auto.state()
    }

    fn status(&self) -> AutoStatus {
        self.state().state
    }

    // ── records ───────────────────────────────────────────────────────────────

    fn audit(&self) -> Vec<Value> {
        std::fs::read_to_string(self.audit_file())
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).expect("an audit row is JSON"))
            .collect()
    }

    fn audit_of(&self, event: &str) -> Vec<Value> {
        self.audit()
            .into_iter()
            .filter(|r| r["event"] == event)
            .collect()
    }

    fn audit_about(&self, id: &str) -> Vec<Value> {
        self.audit()
            .into_iter()
            .filter(|r| r["decision_id"] == id)
            .collect()
    }

    /// The grant given last (only the audit file ever holds it in the open).
    fn grant(&self) -> String {
        self.audit()
            .iter()
            .rev()
            .find(|r| r["event"] == "armed" || r["event"] == "reconfirmed")
            .and_then(|r| r["grant_id"].as_str())
            .expect("a grant")
            .to_string()
    }

    fn lines(&self, kind: ActivityKind) -> Vec<ActivityEntry> {
        self.log
            .load()
            .into_iter()
            .filter(|e| e.kind == kind)
            .collect()
    }

    fn labels(&self, kind: ActivityKind) -> Vec<String> {
        self.lines(kind)
            .into_iter()
            .map(|e| e.focus_label.unwrap_or_default())
            .collect()
    }

    // ── decisions ─────────────────────────────────────────────────────────────

    /// Put the PRs on GitHub as `edit` says and record the decision.
    fn propose_as(&self, new: NewDecision, edit: impl Fn(&mut FakePr)) -> PerriDecision {
        for pr in &new.prs {
            let mut fake = FakePr {
                head: pr.head_sha.clone(),
                ..FakePr::default()
            };
            edit(&mut fake);
            self.gh
                .lock()
                .prs
                .insert((pr.repo.clone(), pr.number), fake);
        }
        self.store.propose(new).expect("proposed")
    }

    fn propose(&self, new: NewDecision) -> PerriDecision {
        self.propose_as(new, |_| {})
    }

    fn get(&self, id: &str) -> PerriDecision {
        self.store.get(id).expect("the decision")
    }

    async fn posted(&self, d: &PerriDecision) -> PerriDecision {
        eventually(&format!("PR #{} to be posted", d.prs[0].number), || {
            self.get(&d.id).state == DecisionState::Posted
        })
        .await;
        self.quiet().await;
        self.get(&d.id)
    }

    async fn skipped(&self, d: &PerriDecision, why: AutoSkip) {
        eventually(
            &format!("PR #{} to be left as {why:?}", d.prs[0].number),
            || self.get(&d.id).auto_skip.is_some() || self.get(&d.id).state.is_ended(),
        )
        .await;
        self.quiet().await;
        let now = self.get(&d.id);
        assert_eq!(now.auto_skip, Some(why), "PR #{}", d.prs[0].number);
        assert_eq!(now.state, DecisionState::Open, "still a person's to answer");
        assert_no_post(self, d, &format!("{why:?}"));
    }

    /// Nothing at all happened to `d`: no POST, no reason, no audit row.
    fn assert_left_alone(&self, d: &PerriDecision, what: &str) {
        assert_no_post(self, d, what);
        assert_eq!(&self.get(&d.id), d, "{what}: the record changed");
        assert!(self.audit_about(&d.id).is_empty(), "{what}: audited");
    }

    /// Wait until the engine recorded an outcome of `d` that posted nothing.
    async fn not_posted(&self, d: &PerriDecision, code: &str) {
        eventually(&format!("PR #{} to end {code}", d.prs[0].number), || {
            self.audit_about(&d.id)
                .iter()
                .any(|r| r["event"] == "not_posted")
        })
        .await;
        self.quiet().await;
        let codes: Vec<Value> = self
            .audit_about(&d.id)
            .iter()
            .map(|r| r["code"].clone())
            .collect();
        assert_eq!(codes, [json!(code)], "PR #{}", d.prs[0].number);
    }

    fn person_answers(&self, d: &PerriDecision, answer: Answer) {
        assert_eq!(
            self.engine.answer(&d.id, answer, mac("desk-mac")),
            AnswerResult::Accepted,
            "a person may still answer PR #{}",
            d.prs[0].number
        );
    }
}

fn assert_no_post(w: &World, d: &PerriDecision, what: &str) {
    for pr in &d.prs {
        assert!(
            w.gh.posts_to(&pr.repo, pr.number).is_empty(),
            "{what}: {}#{} was posted",
            pr.repo,
            pr.number
        );
    }
}

fn pr_in(repo: &str, n: u64) -> DecisionPr {
    DecisionPr {
        repo: repo.into(),
        number: n,
        head_sha: format!("{n:040x}"),
        title: format!("Change {n}"),
        author: "octocat".into(),
        changed_lines: Some(12),
        ci: CiState::Success,
        protected: false,
    }
}

fn draft(event: ReviewEvent, body: &str, comment: &str) -> ReviewDraft {
    ReviewDraft {
        event,
        body: body.into(),
        comments: vec![InlineComment {
            path: "src/lib.rs".into(),
            line: 12,
            side: Side::Right,
            body: comment.into(),
        }],
    }
}

/// An eligible decision: high confidence, nothing flagged, clean text.
fn approve(n: u64) -> NewDecision {
    NewDecision {
        run_id: None,
        kind: DecisionKind::Single,
        prs: vec![pr_in(REPO, n)],
        recommendation: Recommendation::Approve,
        confidence: Confidence::High,
        checks_incomplete: false,
        denied_commands: 0,
        draft_secret: false,
        counts: FindingCounts::default(),
        reasoning: "Small change with tests.".into(),
        reasoning_redacted: false,
        draft: Some(draft(
            ReviewEvent::Approve,
            "Looks good. One small note.",
            "Prefer an early return here.",
        )),
        batch_label: None,
    }
}

fn request_changes(n: u64) -> NewDecision {
    NewDecision {
        recommendation: Recommendation::RequestChanges,
        draft: Some(draft(
            ReviewEvent::RequestChanges,
            "Please add a test for the empty list.",
            "This panics when the list is empty.",
        )),
        ..approve(n)
    }
}

fn batch(members: &[u64]) -> NewDecision {
    NewDecision {
        kind: DecisionKind::Batch,
        prs: members.iter().map(|n| pr_in(REPO, *n)).collect(),
        draft: None,
        batch_label: Some(BatchLabel::DependencyBumps),
        ..approve(0)
    }
}

fn keys(v: &Value) -> HashSet<String> {
    v.as_object().unwrap().keys().cloned().collect()
}

fn set(names: &[&str]) -> HashSet<String> {
    names.iter().map(|s| s.to_string()).collect()
}

// ═════════════════════════════════════════════════════════════════════════════
// 1. off by default
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn auto_mode_is_off_until_a_person_turns_it_on_and_an_eligible_decision_waits_for_a_person() {
    let w = World::new().await;
    let s = w.state();
    assert_eq!(s.state, AutoStatus::Off);
    assert_eq!((s.armed_at_ms, s.armed_by.clone()), (None, None));
    assert!(!s.configured_at_mac);

    let d = w.propose(approve(1));
    w.quiet().await;
    w.assert_left_alone(&d, "off");
    assert_eq!(w.gh.asked_about(REPO), 0, "GitHub was not even asked");
    assert!(w.audit().is_empty() && w.log.load().is_empty());
    assert_eq!(w.status(), AutoStatus::Off);

    // A new permission is not about it either.
    w.arm();
    let next = w.propose(approve(2));
    w.posted(&next).await;
    w.assert_left_alone(&d, "after it was turned on");
}

// ═════════════════════════════════════════════════════════════════════════════
// 2. on: exactly the recommendation, once, and all of it on record
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn an_eligible_decision_posts_exactly_its_recommendation_once_and_is_audited_counted_and_logged(
) {
    let w = World::on().await;
    for (n, new) in [(7, approve(7)), (8, request_changes(8))] {
        let d = w.propose(new);
        let answer = auto_answer(&d).unwrap();
        let review = review_for(&d, answer).unwrap();
        let after = w.posted(&d).await;

        let posts = w.gh.posts_to(REPO, n);
        assert_eq!(posts.len(), 1, "exactly once");
        assert_eq!(
            posts[0].body,
            serde_json::to_vec(&post_body(&review, &d.prs[0].head_sha)).unwrap(),
            "byte for byte, pinned to the head"
        );
        let answered = after.answered.clone().unwrap();
        assert_eq!(answered.by.kind, AnsweredByKind::Auto);
        assert_eq!(answered.answer, answer);

        let rows = w.audit_about(&d.id);
        assert_eq!(rows.len(), 1, "{rows:?}");
        let row = &rows[0];
        assert_eq!(
            keys(row),
            set(&[
                "at",
                "event",
                "grant_id",
                "decision_id",
                "repo",
                "number",
                "head",
                "review_event",
                "review_id",
                "text_sha256",
                "confidence",
            ])
        );
        assert_eq!(row["event"], "posted");
        assert_eq!(row["repo"], REPO);
        assert_eq!(row["number"], n);
        assert_eq!(row["head"], json!(d.prs[0].head_sha));
        assert_eq!(row["head"].as_str().unwrap().len(), 40);
        assert_eq!(
            row["review_id"],
            json!(after.outcome.as_ref().unwrap().review_ids[0])
        );
        assert_eq!(row["text_sha256"], json!(review_digest(&review)));
        assert_eq!(row["confidence"], "high");
        assert_eq!(row["grant_id"], json!(w.grant()));
    }
    assert_eq!(w.gh.posts().len(), 2);
    let s = w.state();
    assert_eq!(s.posts_since_armed, 2);
    assert_eq!(s.last_post_at_ms, Some(w.clock.now_ms()));
    assert_eq!(s.state, AutoStatus::On);
    assert_eq!(w.labels(ActivityKind::AutoPosted), ["repo #7", "repo #8"]);
    assert_eq!(w.lines(ActivityKind::AutoModeOn).len(), 1);

    let armed = w.audit_of("armed");
    assert_eq!(armed.len(), 1);
    assert_eq!(armed[0]["by"], json!({"kind": "mac", "name": HOST}));
    assert_eq!(armed[0]["rules_version"], AUTO_RULES_VERSION);
}

#[tokio::test]
async fn a_batch_gets_a_bare_approval_per_pr_and_a_row_a_line_and_a_count_for_each() {
    let w = World::on().await;
    let d = w.propose(batch(&[1, 2, 3]));
    w.posted(&d).await;
    for n in 1..=3 {
        let posts = w.gh.posts_to(REPO, n);
        assert_eq!(posts.len(), 1);
        let body = posts[0].json();
        assert_eq!(body["event"], "APPROVE");
        assert_eq!(body["body"], "");
        assert!(body.get("comments").is_none());
    }
    assert_eq!(w.audit_of("posted").len(), 3);
    assert_eq!(w.state().posts_since_armed, 3);
    assert_eq!(
        w.labels(ActivityKind::AutoPosted),
        ["repo #1", "repo #2", "repo #3"]
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// 3. never retroactive
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_decision_proposed_a_moment_before_it_was_turned_on_is_never_posted_even_if_not_yet_considered(
) {
    let w = World::new().await;
    // No await between the two: the runner has not seen the decision when auto
    // mode is turned on, so only its own time can keep it out.
    let before = w.propose(approve(1));
    w.clock.set(before.created_at.timestamp_millis() + 1);
    w.arm();
    w.quiet().await;
    w.assert_left_alone(&before, "proposed 1 ms before");

    tokio::time::sleep(Duration::from_millis(5)).await;
    let after = w.propose(approve(2));
    w.posted(&after).await;
    w.assert_left_alone(&before, "after another was posted");
    assert_eq!(w.gh.posts().len(), 1);
}

#[tokio::test]
async fn turning_it_off_and_on_again_does_not_pick_up_what_was_proposed_in_between() {
    let w = World::on().await;
    w.auto.off(By::mac(HOST)).unwrap();
    let d = w.propose(approve(1));
    w.clock.set(d.created_at.timestamp_millis() + 1);
    w.arm();
    w.quiet().await;
    w.assert_left_alone(&d, "proposed while off");
}

#[tokio::test]
async fn a_start_posts_nothing_for_a_decision_that_was_already_there() {
    let mut w = World::on().await;
    // The daemon dies before the runner looks at it.
    w.stop().await;
    let d = w.propose(approve(1));
    w.restart().await;
    assert_eq!(w.status(), AutoStatus::On, "it stayed on");
    w.assert_left_alone(&d, "at start");

    let next = w.propose(approve(2));
    w.posted(&next).await;
    w.assert_left_alone(&d, "later");
}

// ═════════════════════════════════════════════════════════════════════════════
// 4. never the operator's own PR
// ═════════════════════════════════════════════════════════════════════════════

/// `propose_decision` itself refuses an own PR (`tests/mcp_perri_propose_decision.rs`),
/// so these records are put past it.
#[tokio::test]
async fn the_operators_own_pr_is_skipped_audited_and_logged_by_the_record_or_by_github() {
    let w = World::on().await;
    // By the record, whatever GitHub says of the author now.
    let mut new = approve(1);
    new.prs[0].author = ME.to_uppercase();
    let by_record = w.propose(new);
    w.skipped(&by_record, AutoSkip::OwnPr).await;
    // By GitHub, whatever the record says.
    let by_github = w.propose_as(approve(2), |p| {
        p.author = ME.into();
        p.association = "OWNER";
    });
    w.skipped(&by_github, AutoSkip::OwnPr).await;

    for (d, n) in [(&by_record, 1), (&by_github, 2)] {
        let rows = w.audit_about(&d.id);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            keys(&rows[0]),
            set(&[
                "at",
                "event",
                "decision_id",
                "repo",
                "number",
                "head",
                "reason"
            ])
        );
        assert_eq!(rows[0]["event"], "skipped");
        assert_eq!(rows[0]["reason"], "own_pr");
        assert_eq!(rows[0]["number"], n);
    }
    assert_eq!(
        w.labels(ActivityKind::AutoSkippedOwnPr),
        ["repo #1", "repo #2"]
    );
    assert_eq!(w.status(), AutoStatus::On, "not a failure");
}

/// The line reads "Not auto-reviewed: authored by you", so it may name only a PR
/// the operator wrote.
#[tokio::test]
async fn in_a_batch_only_the_operators_own_pr_is_logged_as_his() {
    let w = World::on().await;
    let mut new = batch(&[1, 2]);
    new.prs[1].author = ME.into();
    let d = w.propose(new);
    w.skipped(&d, AutoSkip::OwnPr).await;
    assert_eq!(w.labels(ActivityKind::AutoSkippedOwnPr), ["repo #2"]);
}

// ═════════════════════════════════════════════════════════════════════════════
// 5. any repository; the config file has no say
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_repository_is_never_a_reason_two_owners_both_post() {
    let w = World::on().await;
    let a = w.propose(approve(1));
    let b = w.propose(NewDecision {
        prs: vec![pr_in(OTHER_REPO, 1)],
        ..approve(1)
    });
    w.posted(&a).await;
    w.posted(&b).await;
    assert_eq!(w.gh.posts_to(REPO, 1).len(), 1);
    assert_eq!(w.gh.posts_to(OTHER_REPO, 1).len(), 1);
}

/// The real `nostromd`, in a hermetic HOME with nothing on PATH (so no `gh`, no
/// token and nobody to call), as `tests/linux_startup.rs` starts it.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_stale_perri_auto_section_is_one_warning_without_its_values_and_turns_nothing_on() {
    use std::process::{Command, Stdio};

    struct Kill(std::process::Child);
    impl Drop for Kill {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let home = tempfile::tempdir().unwrap();
    let path = tempfile::tempdir().unwrap();
    let config = home.path().join(".config").join("nostromo");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("config.toml"),
        "[perri_auto]\nrepos = [\"value-marker/one\"]\nmax_posts_per_hour = 7431920586174\n\
         allow_on_work_egress = true\nenabled = true\n",
    )
    .unwrap();
    let _child = Kill(
        Command::new(env!("CARGO_BIN_EXE_nostromd"))
            .env_clear()
            .env("HOME", home.path())
            .env("PATH", path.path())
            .env("RUST_LOG", "info")
            .env("NOSTROMO_KEEP_AWAKE", "off")
            .env("NOSTROMD_TCP_ADDR", "127.0.0.1:0")
            .env("NOSTROMD_WS_ADDR", "127.0.0.1:0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn nostromd"),
    );
    let socket = home.path().join(".nostromo").join("nostromd.sock");
    eventually("the daemon's socket", || {
        std::os::unix::net::UnixStream::connect(&socket).is_ok()
    })
    .await;
    let mut conn = Rig::unix_at(&socket, vec![]).await;
    let (state, _) = auto_get(&mut conn).await;
    let state = state.expect("a state");
    assert!(!state.state.is_armed(), "{state:?}");
    assert_eq!(state.armed_at_ms, None);

    let mut log = String::new();
    for entry in std::fs::read_dir(home.path().join(".cache/nostromd/log")).unwrap() {
        log += &std::fs::read_to_string(entry.unwrap().path()).unwrap_or_default();
    }
    let about: Vec<&str> = log.lines().filter(|l| l.contains("[perri_auto]")).collect();
    assert_eq!(about.len(), 1, "one warning: {about:?}");
    assert!(about[0].contains("WARN"), "{}", about[0]);
    for key in ["repos", "max_posts_per_hour", "allow_on_work_egress"] {
        assert!(about[0].contains(key), "{key} is named: {}", about[0]);
    }
    for value in ["value-marker", "7431920586174"] {
        assert!(!log.contains(value), "{value} was logged");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// 6. what her own record rules out
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn each_reason_in_her_own_record_reaches_the_card_and_the_audit_and_nothing_is_posted() {
    let w = World::on().await;
    type Change = fn(&mut NewDecision);
    let cases: [(&str, Change, AutoSkip); 6] = [
        (
            "low",
            |d| d.confidence = Confidence::Low,
            AutoSkip::LowConfidence,
        ),
        (
            "medium",
            |d| d.confidence = Confidence::Medium,
            AutoSkip::LowConfidence,
        ),
        (
            "discuss",
            |d| {
                d.recommendation = Recommendation::Discuss;
                d.draft = None;
            },
            AutoSkip::Recommendation,
        ),
        (
            "checks_incomplete",
            |d| d.checks_incomplete = true,
            AutoSkip::ChecksIncomplete,
        ),
        (
            "denied_commands",
            |d| d.denied_commands = 1,
            AutoSkip::CommandsDenied,
        ),
        (
            "draft_secret",
            |d| d.draft_secret = true,
            AutoSkip::SecretInDraft,
        ),
    ];
    for (i, (what, change, why)) in cases.into_iter().enumerate() {
        let mut new = approve(i as u64 + 1);
        change(&mut new);
        let d = w.propose(new);
        w.skipped(&d, why).await;
        let rows = w.audit_about(&d.id);
        assert_eq!(rows.len(), 1, "{what}");
        assert_eq!(rows[0]["event"], "skipped", "{what}");
        assert_eq!(rows[0]["reason"], why.as_str(), "{what}");
    }
    assert!(w.gh.posts().is_empty());
    assert_eq!(w.status(), AutoStatus::On, "a skip is no failure");
}

/// A `skip` recommendation is `left` from the start (it has no card), and
/// `auto_skip` belongs to an open decision (`docs/perri-decisions.md`): the audit
/// is where its reason is.
#[tokio::test]
async fn a_skip_recommendation_is_never_posted_and_the_audit_says_why() {
    let w = World::on().await;
    let d = w.propose(NewDecision {
        recommendation: Recommendation::Skip,
        draft: None,
        ..approve(1)
    });
    eventually("the audit row", || !w.audit_about(&d.id).is_empty()).await;
    w.quiet().await;
    let rows = w.audit_about(&d.id);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["event"], "skipped");
    assert_eq!(rows[0]["reason"], "recommendation");
    assert_eq!(w.get(&d.id).state, DecisionState::Left);
    assert_no_post(&w, &d, "skip");
}

#[tokio::test]
async fn a_head_the_operator_already_reviewed_is_left() {
    let w = World::on().await;
    let new = approve(1);
    w.queue.send_replace(Some(PrQueueSnapshot {
        generated_at: Some(Utc::now()),
        items: vec![PrQueueItem {
            repo: REPO.into(),
            number: 1,
            my_last_reviewed_head: Some(new.prs[0].head_sha.clone()),
            ..Default::default()
        }],
        ..Default::default()
    }));
    let d = w.propose(new);
    w.skipped(&d, AutoSkip::AlreadyReviewed).await;
}

/// A review of the operator's own on `commit`, as GitHub lists it.
fn own_review(commit: &str, state: &str, days_ago: i64) -> Value {
    let at = Utc::now() - chrono::Duration::days(days_ago);
    json!({
        "id": 1, "user": {"login": ME}, "commit_id": commit,
        "submitted_at": at.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        "state": state, "body": "",
    })
}

/// A queue snapshot with a row for PR `n`.
fn queue_row(n: u64, reviewed: Option<String>, stale: bool) -> PrQueueSnapshot {
    PrQueueSnapshot {
        generated_at: Some(Utc::now() - chrono::Duration::days(if stale { 2 } else { 0 })),
        items: vec![PrQueueItem {
            repo: REPO.into(),
            number: n,
            my_last_reviewed_head: reviewed,
            ..Default::default()
        }],
        stale,
        error: stale.then(|| "the fetch failed".to_string()),
        ..Default::default()
    }
}

/// Only GitHub's own list knew: nothing posted, open again, and on record.
async fn left_for_the_own_review(w: &World, d: &PerriDecision) {
    w.skipped(d, AutoSkip::AlreadyReviewed).await;
    w.not_posted(d, "answered_on_github").await;
}

/// Three in one world: were they failures, the third would have turned it off.
#[tokio::test]
async fn an_own_review_the_queue_does_not_know_of_is_never_reviewed_over() {
    let w = World::on().await;
    type Queue = fn(u64) -> Option<PrQueueSnapshot>;
    let cases: [(&str, Queue); 3] = [
        ("no snapshot at all", |_| None),
        ("a row with no reviewed head", |n| {
            Some(queue_row(n, None, false))
        }),
        ("a stale snapshot", |n| {
            Some(queue_row(n, Some(head('0')), true))
        }),
    ];
    for (n, (what, queue)) in (1u64..).zip(cases) {
        w.queue.send_replace(queue(n));
        let d = w.propose_as(approve(n), |p| {
            let own = own_review(&p.head, "APPROVED", 3);
            p.reviews.push(own);
        });
        left_for_the_own_review(&w, &d).await;
        assert_eq!(w.status(), AutoStatus::On, "{what}");
    }
    let next = w.propose(approve(9));
    w.posted(&next).await;
}

#[tokio::test]
async fn an_own_change_request_on_the_head_is_never_replaced_by_an_auto_approval() {
    let w = World::on().await;
    let d = w.propose_as(approve(1), |p| {
        let own = own_review(&p.head, "CHANGES_REQUESTED", 5);
        p.reviews.push(own);
    });
    left_for_the_own_review(&w, &d).await;
    assert_eq!(w.status(), AutoStatus::On);
    // A person who means to may still approve.
    w.person_answers(&d, Answer::Approve);
    w.posted(&d).await;
    assert_eq!(w.gh.posts_to(REPO, 1).len(), 1);
    let next = w.propose(approve(2));
    w.posted(&next).await;
}

/// GitHub's list stays silent about the first review, so only the daemon's own
/// record can stop the second, before and after a restart.
#[tokio::test]
async fn a_head_auto_mode_posted_is_not_reviewed_again_though_github_does_not_show_the_review() {
    for restart in [false, true] {
        let mut w = World::on().await;
        let first = w.propose_as(approve(1), |p| p.silent = true);
        w.posted(&first).await;
        if restart {
            w.restart().await;
        }

        let again = w.store.propose(approve(1)).expect("proposed again");
        eventually("the second proposal to be decided", || {
            let now = w.get(&again.id);
            now.auto_skip.is_some() || now.state.is_ended()
        })
        .await;
        w.quiet().await;
        let now = w.get(&again.id);
        assert_eq!(
            (now.state, now.auto_skip),
            (DecisionState::Open, Some(AutoSkip::AlreadyReviewed)),
            "restart: {restart}"
        );
        assert_eq!(w.gh.posts_to(REPO, 1).len(), 1, "restart: {restart}");
        let rows = w.audit_about(&again.id);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["event"], "skipped");
        assert_eq!(rows[0]["reason"], "already_reviewed");
        assert_eq!(w.status(), AutoStatus::On);

        // A new head is another matter.
        let mut new = approve(1);
        new.prs[0].head_sha = head('b');
        let pushed = w.propose(new);
        w.posted(&pushed).await;
        assert_eq!(w.gh.posts_to(REPO, 1).len(), 2, "restart: {restart}");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// 7. CI
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn an_approval_waits_for_green_checks_and_a_person_may_still_post_it() {
    let w = World::on().await;
    for (n, checks) in [(1, Checks::Pending), (2, Checks::Red)] {
        let d = w.propose_as(approve(n), |p| p.checks = checks);
        w.skipped(&d, AutoSkip::CiNotGreen).await;
        w.person_answers(&d, Answer::Approve);
        let after = w.posted(&d).await;
        assert_eq!(after.answered.unwrap().by.kind, AnsweredByKind::Mac);
        assert_eq!(w.gh.posts_to(REPO, n).len(), 1);
    }
    let s = w.state();
    assert_eq!(s.posts_since_armed, 0, "a person's post is not auto mode's");
    assert_eq!(s.state, AutoStatus::On);
    assert!(w.audit_of("posted").is_empty());
}

#[tokio::test]
async fn a_change_request_posts_whatever_the_checks_say() {
    let w = World::on().await;
    for (n, checks) in [(1, Checks::Red), (2, Checks::Pending)] {
        let d = w.propose_as(request_changes(n), |p| p.checks = checks);
        w.posted(&d).await;
        assert_eq!(w.gh.posts_to(REPO, n)[0].json()["event"], "REQUEST_CHANGES");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// 8. the kill switch
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn off_between_the_answer_and_the_post_stops_the_post() {
    let w = World::on().await;
    let grant = w.grant();
    let auto = Arc::clone(&w.auto);
    w.gh.on(At::BeforeThePost, move || {
        assert_eq!(auto.off(By::local(HOST)), Ok(true));
    });
    let d = w.propose(approve(1));
    w.skipped(&d, AutoSkip::TurnedOff).await;
    assert_eq!(w.status(), AutoStatus::Off);
    assert!(!w.auto.still_armed(&grant));

    let rows = w.audit_about(&d.id);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["code"], "turned_off");
    assert_eq!(
        keys(&rows[0]),
        set(&[
            "at",
            "event",
            "grant_id",
            "decision_id",
            "repo",
            "number",
            "head",
            "review_event",
            "text_sha256",
            "confidence",
            "code",
        ]),
        "a posted row minus the review id, plus the code"
    );
    let off = w.audit_of("turned_off");
    assert_eq!(off.len(), 1);
    assert_eq!(off[0]["by"], json!({"kind": "local", "name": HOST}));

    // Nothing new starts either.
    let next = w.propose(approve(2));
    w.quiet().await;
    w.assert_left_alone(&next, "after off");
}

#[tokio::test]
async fn off_between_two_prs_of_a_batch_stops_the_rest() {
    let w = World::on().await;
    let auto = Arc::clone(&w.auto);
    w.gh.on(At::DuringThePost, move || {
        auto.off(By::mac(HOST)).unwrap();
    });
    let d = w.propose(batch(&[1, 2, 3]));
    eventually("the outcome", || w.get(&d.id).state.is_ended()).await;
    w.quiet().await;
    assert_eq!(w.gh.posts_to(REPO, 1).len(), 1, "already sent");
    assert!(w.gh.posts_to(REPO, 2).is_empty());
    assert!(w.gh.posts_to(REPO, 3).is_empty());
}

#[tokio::test]
async fn a_post_already_sent_when_it_is_turned_off_completes_and_is_recorded() {
    let w = World::on().await;
    let auto = Arc::clone(&w.auto);
    w.gh.on(At::DuringThePost, move || {
        assert_eq!(auto.off(By::mac(HOST)), Ok(true));
    });
    let d = w.propose(approve(1));
    let after = w.posted(&d).await;
    let rows = w.audit_about(&d.id);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["event"], "posted");
    assert_eq!(
        rows[0]["review_id"],
        json!(after.outcome.unwrap().review_ids[0])
    );
    assert_eq!(w.labels(ActivityKind::AutoPosted), ["repo #1"]);
    assert_eq!(w.status(), AutoStatus::Off, "and it stays off");
}

#[tokio::test]
async fn off_is_idempotent_and_the_second_records_nothing() {
    let w = World::on().await;
    assert_eq!(w.auto.off(By::mac(HOST)), Ok(true));
    assert_eq!(w.auto.off(By::local(HOST)), Ok(false));
    assert_eq!(w.audit_of("turned_off").len(), 1);
    assert_eq!(w.lines(ActivityKind::AutoModeOff).len(), 1);
    assert_eq!(w.state().ended_by, Some(By::mac(HOST)));
}

// ── over the daemon's socket ─────────────────────────────────────────────────

/// A daemon whose socket speaks for `w`.
async fn socket(w: &World) -> Rig {
    let rig = Rig::new().await;
    {
        let mut mgr = rig.session_mgr.lock().unwrap();
        mgr.configure_perri_decisions(Arc::clone(&w.engine));
        mgr.configure_perri_auto(Arc::clone(&w.auto));
    }
    rig
}

type Answered = (Option<AutoState>, Option<AutoSetError>);

/// The answer to `msg` (which carries `rid`), and the frame as it was sent.
async fn auto_ask(conn: &mut Conn, rid: &str, msg: &ClientMsg) -> (Answered, Value) {
    conn.send_verbatim(msg).await;
    let m = conn
        .next_matching(
            "perri_auto_state",
            |m| matches!(m, ServerMsg::PerriAutoState { request_id: Some(r), .. } if r == rid),
        )
        .await;
    let raw = conn
        .raw
        .iter()
        .rev()
        .map(|r| serde_json::from_str::<Value>(r).unwrap())
        .find(|v| v["request_id"] == rid)
        .unwrap();
    match m {
        ServerMsg::PerriAutoState { auto, error, .. } => ((auto, error), raw),
        _ => unreachable!(),
    }
}

async fn auto_get(conn: &mut Conn) -> Answered {
    let rid = request_id();
    let msg = ClientMsg::PerriAutoGet {
        request_id: rid.clone(),
    };
    auto_ask(conn, &rid, &msg).await.0
}

/// What a `perri_auto_set` asks for.
#[derive(Clone, Debug, Default)]
struct Ask {
    enabled: bool,
    reconfirm: bool,
    digest: Option<String>,
    nonce: Option<String>,
}

async fn auto_set(conn: &mut Conn, ask: Ask) -> (Answered, Value) {
    let rid = request_id();
    let msg = ClientMsg::PerriAutoSet {
        request_id: rid.clone(),
        enabled: ask.enabled,
        reconfirm: ask.reconfirm,
        scope_digest: ask.digest,
        operator_nonce: ask.nonce,
    };
    auto_ask(conn, &rid, &msg).await
}

fn turn_on(nonce: Option<String>) -> Ask {
    Ask {
        enabled: true,
        digest: Some(scope_digest(AUTO_RULES_VERSION)),
        nonce,
        ..Ask::default()
    }
}

#[tokio::test]
async fn the_operator_app_with_its_nonce_turns_it_on_and_the_next_eligible_decision_posts() {
    let w = World::new().await;
    let rig = socket(&w).await;
    let mut app = rig.unix(vec![], true).await;
    assert!(app.features().iter().any(|f| f == FEATURE_PERRI_AUTO));
    let nonce = app.operator_nonce();
    let ((state, error), raw) = auto_set(&mut app, turn_on(nonce)).await;
    assert_eq!(error, None);
    let state = state.unwrap();
    assert_eq!(state.state, AutoStatus::On);
    assert_eq!(state.armed_by, Some(By::mac(HOST)));
    assert_eq!(state.account, ME);
    assert!(state.configured_at_mac);
    assert!(!raw.to_string().contains(&w.grant()), "no grant on a wire");

    let d = w.propose(approve(1));
    w.posted(&d).await;
    assert_eq!(w.gh.posts().len(), 1);
    // The app that asked is told of the change.
    let pushed = app
        .next_matching("the count to be pushed", |m| {
            matches!(m, ServerMsg::PerriAutoState { request_id: None, auto: Some(a), .. }
                if a.posts_since_armed == 1)
        })
        .await;
    drop(pushed);

    let rid = request_id();
    app.send(&ClientMsg::PerriAutoLog {
        request_id: rid.clone(),
        since_ms: None,
        limit: 200,
    })
    .await;
    let rows = app
        .next_matching("the audit", |m| {
            matches!(m, ServerMsg::PerriAutoLogRows { .. })
        })
        .await;
    let rows = serde_json::to_value(rows).unwrap();
    let events: Vec<&str> = rows["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["event"].as_str().unwrap())
        .collect();
    assert_eq!(events, ["armed", "posted"], "oldest first");
    for raw in &app.raw {
        assert!(!raw.contains(&w.grant()), "a grant left on a wire: {raw}");
    }
}

#[tokio::test]
async fn nobody_but_the_operator_app_with_its_own_nonce_turns_it_on_or_keeps_it_on() {
    let w = World::new().await;
    let rig = socket(&w).await;
    let mut app = rig.unix(vec![], true).await;
    let other = rig.unix(vec![], true).await;
    let mut plain = rig.unix(vec![], false).await;
    let mine = app.operator_nonce();
    let others = other.operator_nonce();
    assert!(mine.is_some() && mine != others);

    // Twice: while it is off, and while it is on (a keep-on would move it).
    for on in [false, true] {
        if on {
            w.arm();
        }
        let before = w.state();
        let grant = on.then(|| w.grant());
        for reconfirm in [false, true] {
            let ask = |nonce: Option<String>| Ask {
                reconfirm,
                ..turn_on(nonce)
            };
            let refused = [
                auto_set(&mut plain, ask(mine.clone())).await,
                auto_set(&mut plain, ask(None)).await,
                auto_set(&mut app, ask(None)).await,
                auto_set(&mut app, ask(Some("made-up".into()))).await,
                auto_set(&mut app, ask(others.clone())).await,
            ];
            for ((state, error), raw) in refused {
                assert_eq!(error, Some(AutoSetError::NotOperatorApp), "{raw}");
                assert_eq!(state, None);
                assert!(raw.get("auto").is_none(), "nothing else is said: {raw}");
            }
        }
        assert_eq!(w.state(), before, "nothing changed");
        if let Some(g) = grant {
            assert!(w.auto.still_armed(&g), "the grant is the same one");
        }
    }
    assert_eq!(w.audit_of("armed").len(), 1, "only the test's own arm");
    assert!(w.audit_of("reconfirmed").is_empty());
}

#[tokio::test]
async fn any_local_peer_turns_it_off_with_no_nonce_and_so_does_the_app() {
    let w = World::new().await;
    let rig = socket(&w).await;
    let mut app = rig.unix(vec![], true).await;
    let mut plain = rig.unix(vec![], false).await;
    for (conn, by) in [(&mut plain, By::local(HOST)), (&mut app, By::mac(HOST))] {
        w.arm();
        let grant = w.grant();
        let ((state, error), _) = auto_set(conn, Ask::default()).await;
        assert_eq!(error, None);
        let state = state.unwrap();
        assert_eq!(state.state, AutoStatus::Off);
        assert_eq!(state.ended_by, Some(by));
        assert!(!w.auto.still_armed(&grant));
        let d = w.propose(approve(w.audit_of("turned_off").len() as u64));
        w.quiet().await;
        w.assert_left_alone(&d, "off");
    }
}

#[tokio::test]
async fn the_app_must_name_the_current_rules_and_can_only_keep_on_what_is_on() {
    let w = World::new().await;
    let rig = socket(&w).await;
    let mut app = rig.unix(vec![], true).await;
    let nonce = app.operator_nonce();
    let keep = |digest: Option<String>| Ask {
        reconfirm: true,
        digest,
        ..turn_on(nonce.clone())
    };
    let ((state, error), _) = auto_set(&mut app, keep(Some(w.digest()))).await;
    assert_eq!(error, Some(AutoSetError::Unavailable));
    assert_eq!(state.unwrap().state, AutoStatus::Off);

    for digest in [None, Some(scope_digest(AUTO_RULES_VERSION + 1))] {
        let ask = Ask {
            digest: digest.clone(),
            ..turn_on(nonce.clone())
        };
        let ((state, error), _) = auto_set(&mut app, ask).await;
        assert_eq!(error, Some(AutoSetError::ScopeChanged), "{digest:?}");
        assert_eq!(state.unwrap().state, AutoStatus::Off);
    }
    assert!(w.audit().is_empty());
}

#[tokio::test]
async fn a_network_peer_can_do_nothing_with_the_local_verbs_and_is_told_nothing() {
    let w = World::on().await;
    let rig = socket(&w).await;
    let mut tcp = rig.tcp_raw().await;
    tcp.handshake(&[], vec![], true).await;
    let minted = rig.mint_device("Sample iPhone");
    let mut phone = rig.device(&minted.token, &[], vec![]).await;
    let before = w.state();
    for conn in [&mut tcp, &mut phone] {
        assert!(!conn.features().iter().any(|f| f == FEATURE_PERRI_AUTO));
        for msg in [
            ClientMsg::PerriAutoGet {
                request_id: "r".into(),
            },
            ClientMsg::PerriAutoSet {
                request_id: "r".into(),
                enabled: false,
                reconfirm: false,
                scope_digest: None,
                operator_nonce: None,
            },
            ClientMsg::PerriAutoLog {
                request_id: "r".into(),
                since_ms: None,
                limit: 10,
            },
        ] {
            conn.send(&msg).await;
            conn.sync().await;
        }
        for m in conn.take_all() {
            assert!(
                !matches!(
                    m,
                    ServerMsg::PerriAutoState { .. } | ServerMsg::PerriAutoLogRows { .. }
                ),
                "{m:?}"
            );
        }
    }
    assert_eq!(w.state(), before);
}

// ═════════════════════════════════════════════════════════════════════════════
// 9. a new grant ends the old one
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn turning_it_on_again_or_keeping_it_on_gives_a_new_grant_and_the_old_one_is_dead() {
    let w = World::on().await;
    let first = w.grant();
    assert!(w.auto.still_armed(&first));
    w.arm();
    let second = w.grant();
    w.keep_on();
    let third = w.grant();
    assert!(first != second && second != third && first != third);
    assert!(!w.auto.still_armed(&first));
    assert!(!w.auto.still_armed(&second));
    assert!(w.auto.still_armed(&third));
    for g in [&first, &second, &third] {
        assert_eq!(g.len(), 22);
    }
    for wrong in ["", "x", "AAAAAAAAAAAAAAAAAAAAAA"] {
        assert!(!w.auto.still_armed(wrong));
    }
}

#[tokio::test]
async fn a_post_not_yet_sent_under_the_old_grant_is_stopped_by_turning_it_on_again_or_keeping_it_on(
) {
    for keep_on in [false, true] {
        let w = World::on().await;
        let (auto, digest) = (Arc::clone(&w.auto), w.digest());
        w.gh.on(At::BeforeThePost, move || {
            let by = By::mac(HOST);
            if keep_on {
                auto.reconfirm(by, &digest).unwrap();
            } else {
                auto.arm(by, &digest).unwrap();
            }
        });
        let d = w.propose(approve(1));
        w.skipped(&d, AutoSkip::TurnedOff).await;
        assert_eq!(w.status(), AutoStatus::On);
        // Under the new one it posts.
        let next = w.propose(approve(2));
        w.posted(&next).await;
        assert_no_post(&w, &d, "the old grant's");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// 10. no cap of its own
// ═════════════════════════════════════════════════════════════════════════════

/// The clock stands still, so all thirty fall in the same hour, minute and
/// millisecond.
#[tokio::test]
async fn thirty_eligible_decisions_in_one_go_are_thirty_reviews_and_it_stays_on() {
    let w = World::on().await;
    let all: Vec<PerriDecision> = (1..=30).map(|n| w.propose(approve(n))).collect();
    for d in &all {
        w.posted(d).await;
    }
    assert_eq!(w.gh.posts().len(), 30);
    for n in 1..=30 {
        assert_eq!(w.gh.posts_to(REPO, n).len(), 1, "#{n} once");
    }
    let s = w.state();
    assert_eq!((s.state, s.trip), (AutoStatus::On, None));
    assert_eq!(s.posts_since_armed, 30);
    assert_eq!(w.audit_of("posted").len(), 30);
}

// ═════════════════════════════════════════════════════════════════════════════
// 11. it turns itself off
// ═════════════════════════════════════════════════════════════════════════════

/// It tripped for `why`: the grant is dead, it is on record, and the next
/// eligible decision is left to a person without a word.
async fn assert_tripped(w: &World, grant: &str, why: Trip, what: &str) {
    eventually(&format!("{what}: a trip"), || {
        w.status() == AutoStatus::Tripped
    })
    .await;
    w.quiet().await;
    let s = w.state();
    assert_eq!(s.trip, Some(why), "{what}");
    assert_eq!(s.lapse, None, "{what}");
    assert_eq!(s.ended_by.as_ref().unwrap().kind, ByKind::Trip, "{what}");
    assert_eq!(s.ended_at_ms, Some(w.clock.now_ms()), "{what}");
    assert!(!w.auto.still_armed(grant), "{what}: the grant is dead");
    let rows = w.audit_of("tripped");
    assert_eq!(rows.len(), 1, "{what}");
    assert_eq!(rows[0]["reason"], why.as_str(), "{what}");
    assert_eq!(rows[0]["grant_id"], json!(grant), "{what}");
    assert_eq!(w.lines(ActivityKind::AutoModeTripped).len(), 1, "{what}");

    let next = w.propose(approve(900));
    w.quiet().await;
    w.assert_left_alone(&next, &format!("{what}: after the trip"));
}

#[tokio::test]
async fn githubs_refusal_of_a_post_turns_it_off() {
    let refusals = [
        ("403", say(403, vec![], "Resource not accessible")),
        ("401", say(401, vec![], "Bad credentials")),
        ("404", say(404, vec![], "Not Found")),
    ];
    for (what, reply) in refusals {
        let w = World::on().await;
        let grant = w.grant();
        let d = w.propose_as(approve(1), |p| p.posts.push_back(reply.clone()));
        w.not_posted(&d, "github_refused").await;
        assert_eq!(w.gh.posts().len(), 1, "never tried again");
        assert_tripped(&w, &grant, Trip::GithubRefused, what).await;
    }
}

#[tokio::test]
async fn githubs_rate_limit_of_any_kind_turns_it_off() {
    let limits = [
        // `retry-after: 0`: the limit is over at once, so what stops the next
        // review is the trip and not the engine's own waiting.
        ("429", say(429, vec![("retry-after", "0")], "Too many")),
        ("429 without a wait", say(429, vec![], "Too many")),
        (
            "403, allowance exhausted",
            say(403, vec![("x-ratelimit-remaining", "0")], "Forbidden"),
        ),
        (
            "403 secondary limit",
            say(
                403,
                vec![("retry-after", "0")],
                "You have exceeded a secondary rate limit",
            ),
        ),
        (
            "403 secondary limit, by its words alone",
            say(403, vec![], "You have exceeded a secondary rate limit"),
        ),
        (
            "403 abuse detection",
            say(
                403,
                vec![("retry-after", "0")],
                "You have triggered an abuse detection mechanism",
            ),
        ),
    ];
    for (what, reply) in limits {
        let w = World::on().await;
        let grant = w.grant();
        let d = w.propose_as(approve(1), |p| p.posts.push_back(reply.clone()));
        w.not_posted(&d, "rate_limited").await;
        assert_eq!(w.gh.posts().len(), 1, "{what}");
        assert_tripped(&w, &grant, Trip::GithubRateLimited, what).await;
    }
}

#[tokio::test]
async fn a_rate_limit_met_while_reading_turns_it_off_too() {
    let limit = say(429, vec![("retry-after", "600")], "Too many");
    // Reading who the author is.
    let w = World::on().await;
    let grant = w.grant();
    let d = w.propose_as(approve(1), |p| p.pulls.push_back(limit.clone()));
    assert_tripped(&w, &grant, Trip::GithubRateLimited, "the author read").await;
    assert_no_post(&w, &d, "the author read");
    // Reading the checks.
    let w = World::on().await;
    let grant = w.grant();
    let d = w.propose_as(approve(1), |p| p.check_runs = Some(limit.clone()));
    assert_tripped(&w, &grant, Trip::GithubRateLimited, "the checks").await;
    assert_no_post(&w, &d, "the checks");
}

#[tokio::test]
async fn a_post_nobody_can_say_the_fate_of_turns_it_off_at_once() {
    let w = World::on().await;
    let grant = w.grant();
    let d = w.propose_as(approve(1), |p| {
        p.posts.push_back(say(502, vec![], "Bad gateway"));
        p.dark_after_post = Some(500);
    });
    assert_tripped(&w, &grant, Trip::OutcomeUnknown, "a lost outcome").await;
    assert_eq!(w.gh.posts_to(REPO, 1).len(), 1, "never posted twice");
    assert_eq!(w.audit_about(&d.id)[0]["code"], "outcome_unknown");
}

#[tokio::test]
async fn a_post_lost_with_the_daemon_turns_it_off_at_the_next_start_unless_github_has_it() {
    // GitHub has no such review.
    let mut w = World::on().await;
    let grant = w.grant();
    w.engine.inject_crash_after_post();
    let lost = w.propose_as(approve(1), |p| p.silent = true);
    eventually("the POST", || w.gh.posts().len() == 1).await;
    w.restart().await;
    assert_tripped(&w, &grant, Trip::OutcomeUnknown, "lost with the daemon").await;
    assert_eq!(w.gh.posts_to(REPO, 1).len(), 1, "never posted twice");
    assert_eq!(w.audit_about(&lost.id)[0]["code"], "outcome_unknown");

    // GitHub has it: recorded as posted, counted, and still on.
    let mut w = World::on().await;
    w.engine.inject_crash_after_post();
    let found = w.propose(approve(1));
    eventually("the POST", || w.gh.posts().len() == 1).await;
    w.restart().await;
    eventually("the row", || !w.audit_about(&found.id).is_empty()).await;
    let row = &w.audit_about(&found.id)[0];
    assert_eq!(row["event"], "posted");
    assert!(row["review_id"].as_u64().is_some());
    let s = w.state();
    assert_eq!((s.state, s.posts_since_armed), (AutoStatus::On, 1));
    assert_eq!(w.gh.posts().len(), 1);
}

/// The start's reconcile says the old post's fate is unknown before the new
/// runner has run; a decision already waiting must not be posted ahead of that.
#[tokio::test]
async fn an_outcome_waiting_to_be_read_is_handled_before_a_new_decision_is_posted() {
    let mut w = World::on().await;
    let grant = w.grant();
    w.engine.inject_crash_after_post();
    let lost = w.propose_as(approve(1), |p| p.silent = true);
    eventually("the POST", || w.gh.posts().len() == 1).await;
    w.restart_cold().await;
    // No await: the runner finds the outcome and the decision together.
    let next = w.propose(approve(2));
    assert_tripped(&w, &grant, Trip::OutcomeUnknown, "lost with the daemon").await;
    w.assert_left_alone(&next, "proposed before the loss was read");
    assert_eq!(w.gh.posts().len(), 1);
    assert_eq!(w.audit_about(&lost.id)[0]["code"], "outcome_unknown");
}

/// The engine's outcome stream holds 64. An outcome auto mode never saw could
/// have been any of the ones that turn it off.
#[tokio::test]
async fn missing_engine_outcomes_turns_it_off() {
    let mut w = World::on().await;
    let grant = w.grant();
    w.engine.idle().await;
    w.stop().await;
    w.d = assemble(&w.uri, w.dir.path(), &w.clock, &w.cfg).await;
    for n in 1..=70 {
        let d = w.propose(approve(n));
        w.person_answers(&d, Answer::Approve);
        w.engine.idle().await;
    }
    assert_eq!(w.gh.posts().len(), 70);
    w.d.start();
    assert_tripped(&w, &grant, Trip::OutcomeUnknown, "missed outcomes").await;
}

/// `n`'s head moved since the decision.
fn moved(p: &mut FakePr) {
    p.head = head('f');
}

#[tokio::test]
async fn three_failures_in_a_row_turn_it_off_and_two_do_not() {
    let w = World::on().await;
    let grant = w.grant();
    for n in 1..=2 {
        let d = w.propose_as(approve(n), moved);
        w.not_posted(&d, "head_moved").await;
        assert_eq!(w.status(), AutoStatus::On, "after {n}");
    }
    let d = w.propose_as(approve(3), moved);
    w.not_posted(&d, "head_moved").await;
    assert_tripped(&w, &grant, Trip::RepeatedFailures, "three moved heads").await;
    assert!(w.gh.posts().is_empty());
}

#[tokio::test]
async fn any_other_way_of_not_posting_counts_toward_the_three() {
    let w = World::on().await;
    let grant = w.grant();
    let closed = w.propose_as(approve(1), |p| p.open = false);
    w.not_posted(&closed, "pr_closed").await;
    // The review's line is not in the diff any more.
    let anchor = w.propose_as(approve(2), |p| {
        p.posts.push_back(say(422, vec![], "Unprocessable"))
    });
    w.not_posted(&anchor, "anchor_gone").await;
    assert_eq!(w.status(), AutoStatus::On);
    // GitHub failed, and has no review: it was not posted.
    let down = w.propose_as(approve(3), |p| {
        p.posts.push_back(say(502, vec![], "Bad gateway"))
    });
    w.not_posted(&down, "github_unreachable").await;
    assert_tripped(&w, &grant, Trip::RepeatedFailures, "three of three kinds").await;
}

#[tokio::test]
async fn a_review_that_is_posted_starts_the_count_again() {
    let w = World::on().await;
    let grant = w.grant();
    for n in [1, 2, 4, 5] {
        let d = w.propose_as(approve(n), moved);
        w.not_posted(&d, "head_moved").await;
        if n == 2 {
            let ok = w.propose(approve(3));
            w.posted(&ok).await;
        }
        assert_eq!(w.status(), AutoStatus::On, "after #{n}");
    }
    let d = w.propose_as(approve(6), moved);
    w.not_posted(&d, "head_moved").await;
    assert_tripped(&w, &grant, Trip::RepeatedFailures, "three after a post").await;
}

#[tokio::test]
async fn an_approval_whose_checks_are_not_green_neither_counts_nor_starts_the_count_again() {
    let w = World::on().await;
    let grant = w.grant();
    // Not a failure, however many.
    for n in 1..=4 {
        let d = w.propose_as(approve(n), |p| p.checks = Checks::Pending);
        w.not_posted(&d, "ci_not_green").await;
    }
    assert_eq!(
        w.status(),
        AutoStatus::On,
        "four pending PRs are no failure"
    );
    for n in [5, 6] {
        let d = w.propose_as(approve(n), moved);
        w.not_posted(&d, "head_moved").await;
    }
    let d = w.propose_as(approve(7), |p| p.checks = Checks::Pending);
    w.not_posted(&d, "ci_not_green").await;
    assert_eq!(w.status(), AutoStatus::On, "two failures are still two");
    let d = w.propose_as(approve(8), moved);
    w.not_posted(&d, "head_moved").await;
    assert_tripped(&w, &grant, Trip::RepeatedFailures, "the third").await;
}

#[tokio::test]
async fn a_post_the_kill_switch_stopped_neither_counts_nor_starts_the_count_again() {
    let w = World::on().await;
    for n in [1, 2] {
        let d = w.propose_as(approve(n), moved);
        w.not_posted(&d, "head_moved").await;
    }
    let (auto, digest) = (Arc::clone(&w.auto), w.digest());
    w.gh.on(At::BeforeThePost, move || {
        auto.reconfirm(By::mac(HOST), &digest).unwrap();
    });
    let d = w.propose(approve(3));
    w.not_posted(&d, "turned_off").await;
    assert_eq!(w.status(), AutoStatus::On);
    let grant = w.grant();
    let d = w.propose_as(approve(4), moved);
    w.not_posted(&d, "head_moved").await;
    assert_tripped(&w, &grant, Trip::RepeatedFailures, "the third").await;
}

#[tokio::test]
async fn the_failures_are_remembered_across_a_restart_and_forgotten_by_a_new_arming() {
    let mut w = World::on().await;
    for n in [1, 2] {
        let d = w.propose_as(approve(n), moved);
        w.not_posted(&d, "head_moved").await;
    }
    w.restart().await;
    w.arm();
    for n in [3, 4] {
        let d = w.propose_as(approve(n), moved);
        w.not_posted(&d, "head_moved").await;
    }
    assert_eq!(w.status(), AutoStatus::On, "a new arming starts at none");
    w.restart().await;
    let grant = w.grant();
    let d = w.propose_as(approve(5), moved);
    w.not_posted(&d, "head_moved").await;
    assert_tripped(&w, &grant, Trip::RepeatedFailures, "over a restart").await;
}

#[tokio::test]
async fn what_happens_to_a_persons_own_post_says_nothing_about_auto_mode() {
    let w = World::on().await;
    let mut new = approve(1);
    new.confidence = Confidence::Low;
    let d = w.propose_as(new, |p| {
        p.posts
            .push_back(say(403, vec![], "Resource not accessible"))
    });
    w.skipped(&d, AutoSkip::LowConfidence).await;
    w.person_answers(&d, Answer::Approve);
    eventually("the outcome", || w.get(&d.id).state.is_ended()).await;
    w.quiet().await;
    assert_eq!(w.gh.posts().len(), 1);
    assert_eq!(w.status(), AutoStatus::On);
    let next = w.propose(approve(2));
    w.posted(&next).await;
}

#[tokio::test]
async fn a_person_can_turn_it_on_again_after_a_trip() {
    let w = World::on().await;
    let dead = w.grant();
    let d = w.propose_as(approve(1), |p| {
        p.posts
            .push_back(say(403, vec![], "Resource not accessible"))
    });
    w.not_posted(&d, "github_refused").await;
    assert_tripped(&w, &dead, Trip::GithubRefused, "403").await;
    w.arm();
    let s = w.state();
    assert_eq!((s.state, s.trip, s.ended_by), (AutoStatus::On, None, None));
    assert_eq!(s.posts_since_armed, 0);
    assert!(!w.auto.still_armed(&dead));
    let next = w.propose(approve(2));
    w.posted(&next).await;
}

// ═════════════════════════════════════════════════════════════════════════════
// 12. seven days, then 72 hours
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn at_seven_days_it_is_due_and_still_posts_and_72_hours_later_it_lapses() {
    let w = World::on().await;
    let armed_at = w.clock.now_ms();
    let grant = w.grant();
    let s = w.state();
    assert_eq!(s.reconfirm_due_at_ms, Some(armed_at + 7 * DAY));
    assert_eq!(s.lapses_at_ms, Some(armed_at + 7 * DAY + 72 * HOUR));

    w.pass(7 * DAY - 1).await;
    assert_eq!(w.status(), AutoStatus::On);
    w.pass(1).await;
    assert_eq!(w.status(), AutoStatus::ReconfirmDue);
    let due = w.propose(approve(1));
    w.posted(&due).await;

    w.pass(72 * HOUR - 1).await;
    assert_eq!(w.status(), AutoStatus::ReconfirmDue);
    let last = w.propose(approve(2));
    w.posted(&last).await;

    w.pass(1).await;
    let s = w.state();
    assert_eq!(s.state, AutoStatus::Lapsed);
    assert_eq!(s.lapse, Some(Lapse::NotReconfirmed));
    assert!(!w.auto.still_armed(&grant));
    eventually("the lapse on record", || w.audit_of("lapsed").len() == 1).await;
    let row = &w.audit_of("lapsed")[0];
    assert_eq!(row["reason"], "not_reconfirmed");
    assert_eq!(row["by"]["kind"], "lapse");
    assert_eq!(w.lines(ActivityKind::AutoModeLapsed).len(), 1);
    assert_eq!(w.state().ended_by.unwrap().kind, ByKind::Lapse);

    let after = w.propose(approve(3));
    w.quiet().await;
    w.assert_left_alone(&after, "lapsed");
    // Keeping it on is for what is on.
    assert_eq!(
        w.auto.reconfirm(By::mac(HOST), &w.digest()),
        Err(ArmError::NotArmed)
    );
    assert_eq!(w.gh.posts().len(), 2);
}

#[tokio::test]
async fn a_lapse_between_the_answer_and_the_post_stops_the_post() {
    let w = World::on().await;
    w.pass(7 * DAY + 72 * HOUR - 1).await;
    let clock = Arc::clone(&w.clock);
    w.gh.on(At::BeforeThePost, move || {
        clock.0.fetch_add(1, Ordering::SeqCst);
    });
    let d = w.propose(approve(1));
    w.skipped(&d, AutoSkip::TurnedOff).await;
}

#[tokio::test]
async fn keeping_it_on_moves_the_deadlines_and_keeps_when_it_was_turned_on() {
    let w = World::on().await;
    let armed_at = w.clock.now_ms();
    let d = w.propose(approve(1));
    w.posted(&d).await;
    w.pass(8 * DAY).await;
    assert_eq!(w.status(), AutoStatus::ReconfirmDue);
    w.keep_on();
    let kept_at = w.clock.now_ms();
    let s = w.state();
    assert_eq!(s.state, AutoStatus::On);
    assert_eq!(s.armed_at_ms, Some(armed_at));
    assert_eq!(s.confirmed_at_ms, Some(kept_at));
    assert_eq!(s.reconfirm_due_at_ms, Some(kept_at + 7 * DAY));
    assert_eq!(s.lapses_at_ms, Some(kept_at + 7 * DAY + 72 * HOUR));
    assert_eq!(s.posts_since_armed, 1, "the same arming");
    assert_eq!(w.audit_of("reconfirmed").len(), 1);
    assert_eq!(w.lines(ActivityKind::AutoModeReconfirmed).len(), 1);

    // Past the first deadlines: still on.
    w.pass(3 * DAY).await;
    assert_eq!(w.status(), AutoStatus::On);
    let d = w.propose(approve(2));
    w.posted(&d).await;
    w.pass(4 * DAY).await;
    assert_eq!(w.status(), AutoStatus::ReconfirmDue);
}

#[tokio::test]
async fn a_restart_in_the_middle_keeps_both_deadlines() {
    let mut w = World::on().await;
    let first = w.state();
    w.pass(4 * DAY).await;
    w.restart().await;
    let s = w.state();
    assert_eq!(s.state, AutoStatus::On);
    assert_eq!(s.armed_at_ms, first.armed_at_ms);
    assert_eq!(s.reconfirm_due_at_ms, first.reconfirm_due_at_ms);
    assert_eq!(s.lapses_at_ms, first.lapses_at_ms);
    w.pass(3 * DAY).await;
    assert_eq!(w.status(), AutoStatus::ReconfirmDue);

    // It lapses while the daemon is not running, and is on record once it is.
    w.stop().await;
    w.clock.0.fetch_add(72 * HOUR, Ordering::SeqCst);
    w.restart().await;
    assert_eq!(w.status(), AutoStatus::Lapsed);
    eventually("the lapse on record", || w.audit_of("lapsed").len() == 1).await;
    let d = w.propose(approve(1));
    w.quiet().await;
    w.assert_left_alone(&d, "lapsed while down");
}

// ═════════════════════════════════════════════════════════════════════════════
// 13. another account
// ═════════════════════════════════════════════════════════════════════════════

fn assert_identity_lapse(w: &World) {
    let s = w.state();
    assert_eq!(s.state, AutoStatus::Lapsed);
    assert_eq!(s.lapse, Some(Lapse::IdentityChanged));
    let rows = w.audit_of("lapsed");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["reason"], "identity_changed");
    assert_eq!(w.lines(ActivityKind::AutoModeLapsed).len(), 1);
}

#[tokio::test]
async fn a_token_of_another_account_ends_it_and_the_decision_is_not_posted_as_anyone() {
    let w = World::on().await;
    let d = w.propose(approve(1));
    w.posted(&d).await;
    w.gh.set_login("someone-else");
    let d = w.propose(approve(2));
    w.skipped(&d, AutoSkip::IdentityChanged).await;
    assert_identity_lapse(&w);
    let next = w.propose(approve(3));
    w.quiet().await;
    w.assert_left_alone(&next, "after the lapse");
}

#[tokio::test]
async fn an_account_changed_while_the_daemon_was_down_ends_it_at_start() {
    let mut w = World::on().await;
    let grant = w.grant();
    w.gh.set_login("someone-else");
    w.restart().await;
    assert_identity_lapse(&w);
    assert!(!w.auto.still_armed(&grant));
    let d = w.propose(approve(1));
    w.quiet().await;
    w.assert_left_alone(&d, "after the lapse");
}

#[tokio::test]
async fn a_decision_proposed_before_the_new_account_was_noticed_is_not_posted_as_it() {
    let mut w = World::on().await;
    w.gh.set_login("someone-else");
    w.restart_cold().await;
    // The runner has not run: the decision is the first thing it sees.
    let d = w.propose(approve(1));
    w.skipped(&d, AutoSkip::IdentityChanged).await;
    assert_identity_lapse(&w);
    let row = &w.audit_about(&d.id)[0];
    assert_eq!(row["reason"], "identity_changed");
}

// ═════════════════════════════════════════════════════════════════════════════
// 14. other rules
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_new_rules_version_ends_it_and_a_device_must_wait_for_the_mac() {
    let mut w = World::with(Cfg {
        egress: HostEgress::Personal,
        ..Cfg::default()
    })
    .await;
    w.arm();
    let old_digest = w.digest();
    let grant = w.grant();
    assert!(w.state().configured_at_mac);
    // Under the same rules a device could turn it on again.
    w.auto.off(By::mac(HOST)).unwrap();
    w.auto.arm(By::device("phone"), &old_digest).unwrap();

    w.cfg.rules = AUTO_RULES_VERSION + 1;
    w.restart().await;
    let s = w.state();
    assert_eq!(s.state, AutoStatus::Lapsed);
    assert_eq!(s.lapse, Some(Lapse::RulesChanged));
    assert_eq!(s.rules_version, AUTO_RULES_VERSION + 1);
    assert!(!s.configured_at_mac);
    assert!(!w.auto.still_armed(&grant));
    assert_eq!(w.audit_of("lapsed")[0]["reason"], "rules_changed");
    let d = w.propose(approve(1));
    w.quiet().await;
    w.assert_left_alone(&d, "other rules");

    let digest = w.digest();
    let phone = || By::device("phone");
    assert_eq!(
        w.auto.arm(phone(), &digest),
        Err(ArmError::NotConfiguredAtMac)
    );
    assert_eq!(
        w.auto.arm(By::mac(HOST), &old_digest),
        Err(ArmError::ScopeChanged),
        "nor does the old rules' digest work at the Mac"
    );
    assert_eq!(w.status(), AutoStatus::Lapsed);

    w.arm();
    w.auto.off(By::mac(HOST)).unwrap();
    w.auto.arm(phone(), &digest).expect("after the Mac did");
    assert_eq!(w.state().armed_by, Some(phone()));
}

#[tokio::test]
async fn a_device_is_never_the_first_to_turn_it_on_and_never_on_a_work_mac() {
    for egress in [HostEgress::Personal, HostEgress::Work] {
        let w = World::with(Cfg {
            egress,
            ..Cfg::default()
        })
        .await;
        let digest = w.digest();
        assert!(w.auto.arm(By::device("phone"), &digest).is_err());
        assert_eq!(w.status(), AutoStatus::Off);
        assert!(w.audit().is_empty());
        if egress == HostEgress::Work {
            w.arm();
            let before = w.state();
            assert!(w.auto.arm(By::device("phone"), &digest).is_err());
            assert!(w.auto.reconfirm(By::device("phone"), &digest).is_err());
            assert_eq!(w.state(), before);
        }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// 15. its file
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn it_is_still_on_after_a_restart_and_its_files_are_the_operators_alone() {
    use std::os::unix::fs::PermissionsExt;
    let mut w = World::on().await;
    let d = w.propose(approve(1));
    w.posted(&d).await;
    let before = w.state();
    w.restart().await;
    assert_eq!(w.state(), before);
    let d = w.propose(approve(2));
    w.posted(&d).await;
    assert_eq!(w.state().posts_since_armed, 2);
    for file in [w.state_file(), w.audit_file()] {
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{}", file.display());
    }
}

/// Every member of an object named `k`, wherever it is, is gone.
fn without(v: &Value, k: &str) -> Value {
    match v {
        Value::Object(m) => m
            .iter()
            .filter(|(name, _)| *name != k)
            .map(|(name, v)| (name.clone(), without(v, k)))
            .collect(),
        other => other.clone(),
    }
}

#[tokio::test]
async fn a_file_that_is_not_a_complete_permission_is_off_with_one_warning_and_posts_nothing() {
    let mut w = World::on().await;
    let whole: Value = serde_json::from_slice(&std::fs::read(w.state_file()).unwrap()).unwrap();
    let mut bad: Vec<(String, String)> = [
        "grant_id",
        "armed_by",
        "armed_at_ms",
        "confirmed_at_ms",
        "login",
        "rules_version",
        "scope_digest",
    ]
    .iter()
    .map(|k| {
        let cut = without(&whole, k);
        assert_ne!(cut, whole, "the file names {k}");
        (format!("no {k}"), cut.to_string())
    })
    .collect();
    let text = whole.to_string();
    bad.push(("cut short".into(), text[..text.len() / 2].into()));
    bad.push(("empty".into(), String::new()));
    bad.push(("not ours".into(), r#"{"state":"on"}"#.into()));

    for (i, (what, bytes)) in bad.iter().enumerate() {
        std::fs::write(w.state_file(), bytes).unwrap();
        w.restart().await;
        assert_eq!(w.status(), AutoStatus::Off, "{what}");
        let d = w.propose(approve(i as u64 + 1));
        w.quiet().await;
        w.assert_left_alone(&d, what);
    }
    // The whole file is a permission.
    std::fs::write(w.state_file(), &text).unwrap();
    w.restart().await;
    assert_eq!(w.status(), AutoStatus::On);
    let d = w.propose(approve(99));
    w.posted(&d).await;
    assert_eq!(w.gh.posts().len(), 1);
}

/// A directory where the file goes: the write fails as a full or read-only disk
/// would make it.
fn block(file: &std::path::Path) {
    let _ = std::fs::remove_file(file);
    std::fs::create_dir_all(file.join("in-the-way")).unwrap();
}

#[tokio::test]
async fn a_permission_that_cannot_be_saved_is_not_given_and_one_that_cannot_be_kept_on_stays_as_it_was(
) {
    let w = World::new().await;
    block(&w.state_file());
    let rig = socket(&w).await;
    let mut app = rig.unix(vec![], true).await;
    let nonce = app.operator_nonce();
    let ((state, error), _) = auto_set(&mut app, turn_on(nonce.clone())).await;
    assert_eq!(error, Some(AutoSetError::SaveFailed));
    let state = state.unwrap();
    assert_eq!(
        (state.state, state.configured_at_mac),
        (AutoStatus::Off, false)
    );
    assert!(w.audit().is_empty());
    let d = w.propose(approve(1));
    w.quiet().await;
    w.assert_left_alone(&d, "not saved");

    std::fs::remove_dir_all(w.state_file()).unwrap();
    w.arm();
    let (before, grant) = (w.state(), w.grant());
    w.clock.0.fetch_add(HOUR, Ordering::SeqCst);
    block(&w.state_file());
    let keep = Ask {
        reconfirm: true,
        ..turn_on(nonce)
    };
    let ((state, error), _) = auto_set(&mut app, keep).await;
    assert_eq!(error, Some(AutoSetError::SaveFailed));
    assert_eq!(state.unwrap(), before);
    assert!(
        w.auto.still_armed(&grant),
        "the permission stands as it was"
    );
}

#[tokio::test]
async fn an_off_that_cannot_be_saved_says_so_and_still_stops_every_post() {
    let w = World::on().await;
    let grant = w.grant();
    block(&w.state_file());
    let rig = socket(&w).await;
    let mut plain = rig.unix(vec![], false).await;
    let ((_, error), _) = auto_set(&mut plain, Ask::default()).await;
    assert_eq!(error, Some(AutoSetError::SaveFailed));
    assert!(!w.auto.still_armed(&grant));
    let d = w.propose(approve(1));
    w.quiet().await;
    w.assert_left_alone(&d, "held off");

    // It is written as soon as it can be.
    std::fs::remove_dir_all(w.state_file()).unwrap();
    w.pass(1).await;
    assert_eq!(w.status(), AutoStatus::Off);
    assert_eq!(w.audit_of("turned_off").len(), 1);
    assert!(w.state_file().is_file());
}

/// A new daemon over the same files: off, and it posts nothing.
async fn assert_restarts_off(w: &mut World, grant: &str, what: &str) {
    w.restart().await;
    assert_eq!(w.status(), AutoStatus::Off, "{what}");
    assert!(!w.auto.still_armed(grant), "{what}");
    let d = w.propose(approve(800));
    w.quiet().await;
    w.assert_left_alone(&d, what);
}

#[tokio::test]
async fn an_off_that_cannot_be_saved_does_not_come_back_as_on_after_a_restart() {
    let mut w = World::on().await;
    let grant = w.grant();
    w.auto.store().fail_writes_for_test(true);
    assert_eq!(w.auto.off(By::mac(HOST)), Err(AutoSetError::SaveFailed));
    assert_restarts_off(&mut w, &grant, "an unsaved off").await;
}

#[tokio::test]
async fn a_trip_that_cannot_be_saved_does_not_come_back_as_on_after_a_restart() {
    let mut w = World::on().await;
    let grant = w.grant();
    let auto = Arc::clone(&w.auto);
    w.gh.on(At::DuringThePost, move || {
        auto.store().fail_writes_for_test(true);
    });
    let d = w.propose_as(approve(1), |p| {
        p.posts
            .push_back(say(403, vec![], "Resource not accessible"))
    });
    w.not_posted(&d, "github_refused").await;
    assert!(!w.auto.still_armed(&grant), "held");
    assert_restarts_off(&mut w, &grant, "an unsaved trip").await;
}

/// The disk works again before the post that was in flight is counted.
#[tokio::test]
async fn an_off_that_failed_while_a_post_was_in_flight_still_restarts_off() {
    let mut w = World::on().await;
    let grant = w.grant();
    let auto = Arc::clone(&w.auto);
    w.gh.on(At::DuringThePost, move || {
        auto.store().fail_writes_for_test(true);
        assert_eq!(auto.off(By::mac(HOST)), Err(AutoSetError::SaveFailed));
        auto.store().fail_writes_for_test(false);
    });
    let d = w.propose(approve(1));
    w.posted(&d).await;
    assert_restarts_off(&mut w, &grant, "a post in flight").await;
}

/// With the runner stopped nothing retries the off, so whatever the count
/// writes is what the next daemon reads.
#[tokio::test]
async fn counting_a_late_outcome_does_not_write_an_unsaved_off_back_to_on() {
    for outcome in [Outcome::Posted, Outcome::Failed] {
        let mut w = World::on().await;
        let grant = w.grant();
        w.stop().await;
        w.auto.store().fail_writes_for_test(true);
        assert_eq!(w.auto.off(By::mac(HOST)), Err(AutoSetError::SaveFailed));
        w.auto.store().fail_writes_for_test(false);
        w.auto.store().count(&grant, outcome);
        assert_restarts_off(&mut w, &grant, &format!("{outcome:?} counted")).await;
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// 16. what may be in the text
// ═════════════════════════════════════════════════════════════════════════════

const UNSAFE_TEXT: [&str; 11] = [
    "thanks @someone",
    "cc @org/team",
    "see https://example.com/x",
    "see WWW.example.com",
    "write to mailto:someone",
    "see [the docs](docs/x.md)",
    "![x](y.png)",
    "[x]: y",
    "<img src=x>",
    "<details>more</details>",
    "fine <!-- hidden --> text",
];

#[tokio::test]
async fn text_that_could_ping_link_or_hide_is_left_to_a_person_wherever_it_is_in_the_review() {
    let w = World::on().await;
    let mut n = 0;
    let mut waiting = Vec::new();
    for text in UNSAFE_TEXT {
        for (event, inline) in [
            (ReviewEvent::Approve, false),
            (ReviewEvent::Approve, true),
            (ReviewEvent::RequestChanges, false),
        ] {
            n += 1;
            let mut new = match event {
                ReviewEvent::Approve => approve(n),
                _ => request_changes(n),
            };
            let draft = new.draft.as_mut().unwrap();
            if inline {
                draft.comments[0].body = text.into();
            } else {
                draft.body = text.into();
            }
            let d = w.propose(new);
            w.skipped(&d, AutoSkip::UnsafeText).await;
            assert_eq!(w.audit_about(&d.id)[0]["reason"], "unsafe_text", "{text:?}");
            waiting.push(d);
        }
    }
    assert!(w.gh.posts().is_empty());

    // A person who read it may post exactly that.
    for d in &waiting[..3] {
        let answer = auto_answer(d).unwrap();
        w.person_answers(d, answer);
        w.posted(d).await;
        let review = review_for(d, answer).unwrap();
        let posts = w.gh.posts_to(REPO, d.prs[0].number);
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].json(), post_body(&review, &d.prs[0].head_sha));
    }
}

/// Text a bot on the repository would act on as the operator's order.
#[tokio::test]
async fn a_line_a_bot_would_take_as_a_command_is_left_to_a_person() {
    for text in [
        "/merge",
        "/lgtm",
        "  /merge",
        "ok\n/approve",
        "ok\r\n  /retest",
        "ok\r/merge",
        "bors r+",
        "Bors merge",
        "BORS r+",
        "bors: r+",
        "ok\n  bors try",
    ] {
        assert!(!auto_text_ok(text), "{text:?} must be refused");
    }
    for text in [
        "src/lib.rs and a/b",
        "either/or",
        "/ alone",
        "// a comment",
        "ok\n// a comment",
        "/1",
        "neighbors r fine",
        "we use bors here",
        "borscht",
    ] {
        assert!(auto_text_ok(text), "{text:?} must pass");
    }

    // In the body and in an inline comment alike.
    let w = World::on().await;
    let mut in_body = approve(1);
    in_body.draft.as_mut().unwrap().body = "ok\n/approve".into();
    let mut inline = approve(2);
    inline.draft.as_mut().unwrap().comments[0].body = "bors r+".into();
    for new in [in_body, inline] {
        let d = w.propose(new);
        w.skipped(&d, AutoSkip::UnsafeText).await;
    }
}

#[tokio::test]
async fn a_bare_approval_has_no_text_to_judge_and_her_reasoning_is_not_posted_so_not_judged() {
    let w = World::on().await;
    let mut bare = approve(1);
    bare.draft = Some(ReviewDraft {
        event: ReviewEvent::Approve,
        body: String::new(),
        comments: vec![],
    });
    let bare = w.propose(bare);
    w.posted(&bare).await;
    let mut reasoned = approve(2);
    reasoned.reasoning = "The author @someone links https://example.com".into();
    let reasoned = w.propose(reasoned);
    w.posted(&reasoned).await;
    let batch = w.propose(NewDecision {
        reasoning: "bumps, see https://example.com".into(),
        ..batch(&[3, 4])
    });
    w.posted(&batch).await;
    for post in w.gh.posts() {
        assert!(!post.json().to_string().contains("example.com"));
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// 17. whose PR it is
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn an_owner_a_member_a_collaborator_and_dependabot_itself_are_trusted() {
    let w = World::on().await;
    for (i, a) in ["OWNER", "MEMBER", "COLLABORATOR"].into_iter().enumerate() {
        let d = w.propose_as(approve(i as u64 + 1), |p| p.association = a);
        w.posted(&d).await;
    }
    for (n, association) in [(10, "NONE"), (11, "CONTRIBUTOR")] {
        let d = w.propose_as(approve(n), |p| {
            p.association = association;
            p.author = "dependabot[bot]".into();
            p.user_type = "Bot";
        });
        w.posted(&d).await;
    }
    assert_eq!(w.gh.posts().len(), 5);
}

#[tokio::test]
async fn anyone_else_and_an_author_github_will_not_name_are_left_to_a_person() {
    let w = World::on().await;
    type Change = fn(&mut FakePr);
    let cases: [(&str, Change); 11] = [
        ("contributor", |p| p.association = "CONTRIBUTOR"),
        ("first-time contributor", |p| {
            p.association = "FIRST_TIME_CONTRIBUTOR"
        }),
        ("first-timer", |p| p.association = "FIRST_TIMER"),
        ("none", |p| p.association = "NONE"),
        ("a word GitHub may add", |p| p.association = "SPONSOR"),
        ("no word at all", |p| p.association = ""),
        ("a user named dependabot[bot]", |p| {
            p.association = "NONE";
            p.author = "dependabot[bot]".into();
            p.user_type = "User";
        }),
        ("another bot", |p| {
            p.association = "NONE";
            p.author = "sample-helper[bot]".into();
            p.user_type = "Bot";
        }),
        ("the read is refused", |p| {
            p.pulls
                .push_back(say(403, vec![], "Resource not accessible"))
        }),
        ("the read is a 404", |p| {
            p.pulls.push_back(say(404, vec![], "Not Found"))
        }),
        ("GitHub is down", |p| {
            p.pulls.push_back(say(500, vec![], "x"))
        }),
    ];
    for (i, (what, change)) in cases.into_iter().enumerate() {
        let d = w.propose_as(approve(i as u64 + 1), change);
        w.skipped(&d, AutoSkip::AuthorNotTrusted).await;
        assert_eq!(
            w.audit_about(&d.id)[0]["reason"],
            "author_not_trusted",
            "{what}"
        );
    }
    assert!(w.gh.posts().is_empty());
    assert_eq!(w.status(), AutoStatus::On);
}

#[tokio::test]
async fn one_untrusted_author_leaves_the_whole_batch() {
    let w = World::on().await;
    for (i, untrusted) in [1u64, 2, 3].into_iter().enumerate() {
        let base = i as u64 * 10;
        let numbers = [base + 1, base + 2, base + 3];
        let new = batch(&numbers);
        for pr in &new.prs {
            w.gh.lock().prs.insert(
                (pr.repo.clone(), pr.number),
                FakePr {
                    head: pr.head_sha.clone(),
                    association: if pr.number == base + untrusted {
                        "CONTRIBUTOR"
                    } else {
                        "MEMBER"
                    },
                    ..FakePr::default()
                },
            );
        }
        let d = w.store.propose(new).unwrap();
        w.skipped(&d, AutoSkip::AuthorNotTrusted).await;
        assert_eq!(w.audit_about(&d.id).len(), 3, "a row for each PR");
    }
    assert!(w.gh.posts().is_empty());
}

// ═════════════════════════════════════════════════════════════════════════════
// Perri not set up on this Mac
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn where_perri_is_off_it_cannot_be_turned_on_and_a_permission_given_before_posts_nothing() {
    let mut w = World::on().await;
    let grant = w.grant();
    w.cfg.perri_enabled = false;
    w.restart_cold().await;
    w.quiet().await;
    assert_eq!(w.status(), AutoStatus::Unavailable);
    assert!(!w.auto.still_armed(&grant));
    assert_eq!(
        w.auto.arm(By::mac(HOST), &w.digest()),
        Err(ArmError::Unavailable)
    );
    let d = w.propose(approve(1));
    w.quiet().await;
    w.assert_left_alone(&d, "Perri is off here");
    // The kill switch works all the same.
    assert_eq!(w.auto.off(By::local(HOST)), Ok(true));
}
