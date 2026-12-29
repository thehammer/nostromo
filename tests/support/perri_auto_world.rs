// Shared by tests/perri_auto_work_host.rs and tests/perri_auto_privacy.rs
// through `include!`, after `support/act_world.rs` (whose satellite, phone, key
// and operator-app helpers it uses as they are; that file is not changed). The
// including file declares `#[path = "support/ws_rig.rs"] mod rig; use rig::*;`
// and `#[path = "support/perri_run_fakes.rs"] mod perri_fakes;`.
//
// A satellite here is act_world's with Perri and her **auto mode** wired in the
// order nostromd wires them: the permission is the engine's gate, the engine is
// attached to it before it reconciles, both are on the session manager before
// the socket is bound, and the service starts before the uplink does. GitHub is
// a local fake. Between the satellite and the primary sits a `Tap`: it passes
// every WebSocket message on and keeps the text of each, so a test reads what
// really left the Mac, byte for byte, whatever the primary made of it.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::AtomicI64;

use nostromo::data::perri_decisions::post::{EngineConfig, TokenSource};
use nostromo::data::perri_decisions::store::NewDecision;
use nostromo::data::perri_decisions::{
    Confidence, DecisionKind as PerriKind, DecisionPr, DecisionStore, Engine as PerriEngine,
    FindingCounts, InlineComment, Recommendation, ReviewDraft, ReviewEvent, Side,
};
use nostromo::data::perri_queue::CiState;
use nostromo::perri_auto::{
    AuditEvent, AuditRow, AutoCard, AutoOp, AutoSetError, AutoState, AutoStatus, By, ByKind, Clock,
    DeviceArm, HostEgress, PerriAuto, PerriAutoDeps,
};
use nostromo::perri_run::{
    DenyCounter, PerriRunConfig, PerriRunHost, PerriRunner, Preflight, RunnerDeps,
};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request as GhRequest, Respond, ResponseTemplate};

/// The work-egress and the personal satellite.
const WORK: &str = "mac-w";
const PERSONAL: &str = "mac-p";
/// A satellite whose frames a test writes by hand.
const RAW: &str = "mac-r";
/// The frame under test.
const CARD: &str = "perri_auto_status";
/// Of [`Canaries::decision`]'s PRs, the one GitHub says is the operator's own
/// (the decision's record names its author as any other's, so the login is in
/// nothing but GitHub's answers).
const OWN_PR: u64 = 2;
const TEN_SECONDS: Duration = Duration::from_secs(10);

// ── canaries ──────────────────────────────────────────────────────────────────

/// One canary: unique per scenario and per field, assembled at run time (the
/// literal is in no source file). Dots, not hyphens, between its parts, so no
/// run of it looks like a token to any redactor.
fn canary(field: &str) -> String {
    let id = uuid::Uuid::new_v4().simple().to_string();
    ["can", "ary.", field, ".", &id[..8], ".", &id[8..16]].concat()
}

/// Everything one Mac's auto mode touches that must not leave it, each with a
/// value of its own.
#[derive(Clone)]
struct Canaries {
    title: String,
    body: String,
    comment: String,
    path: String,
    reasoning: String,
    /// The GitHub account behind the token: the operator.
    login: String,
    /// The PR's author.
    author: String,
    /// What GitHub says in a refusal's body.
    gh_message: String,
    /// The Mac's own name, as `By` records it at that Mac.
    mac: String,
    repo: String,
    number: u64,
    head: String,
    /// The first review id GitHub gives.
    review_id: u64,
}

impl Canaries {
    fn new() -> Canaries {
        let id = uuid::Uuid::new_v4();
        let n = u64::from(id.as_fields().0 % 900_000);
        let hex = |u: uuid::Uuid| u.simple().to_string();
        Canaries {
            title: canary("title"),
            body: canary("body"),
            comment: canary("comment"),
            path: canary("path"),
            reasoning: canary("reasoning"),
            login: canary("login"),
            author: canary("author"),
            gh_message: canary("github"),
            mac: canary("mac"),
            repo: format!("owner/repo-{}", &hex(id)[..8]),
            number: 4_000_000 + n,
            head: format!("{}{}", hex(uuid::Uuid::new_v4()), &hex(id)[..8]),
            review_id: 800_000_000 + n * 10,
        }
    }

    /// A decision's text and the account: what auto mode puts nowhere at all
    /// (its own audit file, the logs and the CLI included).
    fn text(&self) -> Vec<&str> {
        vec![
            &self.title,
            &self.body,
            &self.comment,
            &self.path,
            &self.reasoning,
            &self.login,
            &self.gh_message,
        ]
    }

    /// The canaries (by field) that `json` quotes: every one of them, the
    /// numbers as whole runs of digits.
    fn found_in(&self, json: &str) -> Vec<&'static str> {
        let mut found: Vec<&'static str> = [
            ("title", &self.title),
            ("body", &self.body),
            ("comment", &self.comment),
            ("path", &self.path),
            ("reasoning", &self.reasoning),
            ("login", &self.login),
            ("author", &self.author),
            ("what GitHub said", &self.gh_message),
            ("the Mac's own name", &self.mac),
            ("repository", &self.repo),
            ("head", &self.head),
        ]
        .iter()
        .filter(|(_, c)| json.contains(c.as_str()))
        .map(|(f, _)| *f)
        .collect();
        // The repository's own name, without its owner.
        if json.contains(self.repo.split('/').nth(1).unwrap()) && !found.contains(&"repository") {
            found.push("repository");
        }
        if contains_digit_run(json, &self.number.to_string()) {
            found.push("PR number");
        }
        for id in self.review_id..self.review_id + 10 {
            if contains_digit_run(json, &id.to_string()) {
                found.push("review id");
            }
        }
        found
    }

    /// A decision auto mode posts: `approve`, high confidence, every check
    /// done, by a trusted author, its text free of links and mentions. PR
    /// `number + n`.
    fn decision(&self, n: u64) -> NewDecision {
        NewDecision {
            run_id: None,
            kind: PerriKind::Single,
            prs: vec![DecisionPr {
                repo: self.repo.clone(),
                number: self.number + n,
                head_sha: self.head.clone(),
                title: format!("Fix the retry {}", self.title),
                author: self.author.clone(),
                changed_lines: Some(12),
                ci: CiState::Success,
                protected: false,
            }],
            recommendation: Recommendation::Approve,
            confidence: Confidence::High,
            checks_incomplete: false,
            denied_commands: 0,
            draft_secret: false,
            counts: FindingCounts::default(),
            reasoning: format!("Small change with tests. {}", self.reasoning),
            reasoning_redacted: false,
            draft: Some(ReviewDraft {
                event: ReviewEvent::Approve,
                body: format!("Looks good. {}", self.body),
                comments: vec![InlineComment {
                    path: format!("src/{}.rs", self.path),
                    line: 3,
                    side: Side::Right,
                    body: format!("A nit: {}", self.comment),
                }],
            }),
            batch_label: None,
        }
    }
}

// ── the fake GitHub ───────────────────────────────────────────────────────────

struct GhState {
    login: String,
    author: String,
    head: String,
    message: String,
    /// This PR is the operator's own.
    own_pr: u64,
    next_review_id: u64,
    /// The status of the next review POST, when it is not a success.
    refuse_next: Option<u16>,
    posts: Vec<Value>,
    unexpected: Vec<String>,
}

struct GhResponder(Arc<Mutex<GhState>>);

impl Respond for GhResponder {
    fn respond(&self, req: &GhRequest) -> ResponseTemplate {
        let mut st = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let ok = |v: Value| ResponseTemplate::new(200).set_body_json(v);
        let path = req.url.path().to_string();
        let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        match (req.method.as_str(), segs.as_slice()) {
            ("GET", ["user"]) => ok(json!({"login": st.login, "id": 1})),
            ("GET", ["repos", _, _, "pulls", num]) => {
                let number: u64 = num.parse().unwrap();
                let author = if number == st.own_pr {
                    &st.login
                } else {
                    &st.author
                };
                ok(json!({
                    "number": number, "state": "open", "merged": false,
                    "title": "t", "body": "b",
                    "head": {"sha": st.head, "ref": "feature"}, "base": {"ref": "main"},
                    "author_association": "MEMBER",
                    "user": {"login": author, "type": "User"},
                }))
            }
            ("GET", ["repos", _, _, "pulls", _, "reviews"]) => ok(json!([])),
            ("GET", ["repos", _, _, "commits", _, "check-runs"]) => ok(json!({
                "total_count": 1,
                "check_runs": [{"name": "ci", "status": "completed", "conclusion": "success"}],
            })),
            ("GET", ["repos", _, _, "commits", sha, "status"]) => ok(json!({
                "state": "success", "sha": sha,
                "statuses": [{"context": "ci/legacy", "state": "success"}],
            })),
            ("POST", ["repos", _, _, "pulls", num, "reviews"]) => {
                if let Some(code) = st.refuse_next.take() {
                    return ResponseTemplate::new(code)
                        .set_body_json(json!({"message": st.message}));
                }
                let mut body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
                body["pr"] = json!(num.parse::<u64>().unwrap());
                let id = st.next_review_id;
                st.next_review_id += 1;
                body["review_id"] = json!(id);
                st.posts.push(body);
                ok(json!({"id": id, "state": "APPROVED"}))
            }
            (method, _) => {
                st.unexpected.push(format!("{method} {path}"));
                ResponseTemplate::new(418)
            }
        }
    }
}

struct FakeGh {
    _server: MockServer,
    uri: String,
    state: Arc<Mutex<GhState>>,
}

impl FakeGh {
    async fn start(c: &Canaries) -> FakeGh {
        let server = MockServer::start().await;
        let state = Arc::new(Mutex::new(GhState {
            login: c.login.clone(),
            author: c.author.clone(),
            head: c.head.clone(),
            message: c.gh_message.clone(),
            own_pr: c.number + OWN_PR,
            next_review_id: c.review_id,
            refuse_next: None,
            posts: Vec::new(),
            unexpected: Vec::new(),
        }));
        Mock::given(any())
            .respond_with(GhResponder(Arc::clone(&state)))
            .mount(&server)
            .await;
        FakeGh {
            uri: server.uri(),
            _server: server,
            state,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, GhState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Every review posted, with the PR's number (`pr`) and the id given.
    fn posts(&self) -> Vec<Value> {
        self.lock().posts.clone()
    }

    fn refuse_next_post(&self, status: u16) {
        self.lock().refuse_next = Some(status);
    }

    /// The daemon used no route but the ones a review needs (no merge).
    fn assert_only_reviews(&self) {
        let st = self.lock();
        assert!(st.unexpected.is_empty(), "{:?}", st.unexpected);
    }
}

// ── the clock ─────────────────────────────────────────────────────────────────

/// Auto mode's wall clock: still, in the minute before the one the test starts
/// in and 17.123 s into it. So a decision made now is never older than an
/// arming, and a time that is not floored to its minute shows, whatever the
/// hour or the date.
struct StillClock(AtomicI64);

impl StillClock {
    fn new() -> Arc<StillClock> {
        let now = real_now_ms() as i64;
        Arc::new(StillClock(AtomicI64::new(
            (now / 60_000 - 1) * 60_000 + 17_123,
        )))
    }

    fn set(&self, ms: i64) {
        self.0.store(ms, Ordering::SeqCst);
    }

    fn advance(&self, by: Duration) {
        self.0.fetch_add(by.as_millis() as i64, Ordering::SeqCst);
    }
}

impl Clock for StillClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

const DAY: Duration = Duration::from_secs(24 * 3600);

// ── the tap ───────────────────────────────────────────────────────────────────

/// A WebSocket relay between a satellite and the primary. It adds nothing and
/// changes nothing; it keeps every text frame of each direction, and can be cut.
struct Tap {
    port: u16,
    up: Arc<Mutex<Vec<String>>>,
    down: Arc<Mutex<Vec<String>>>,
    open: tokio::sync::watch::Sender<bool>,
}

impl Tap {
    async fn start(primary_port: u16) -> Tap {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (open, is_open) = tokio::sync::watch::channel(true);
        let up: Arc<Mutex<Vec<String>>> = Arc::default();
        let down: Arc<Mutex<Vec<String>>> = Arc::default();
        let (u, d) = (Arc::clone(&up), Arc::clone(&down));
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                if *is_open.borrow() {
                    tokio::spawn(relay(
                        sock,
                        primary_port,
                        Arc::clone(&u),
                        Arc::clone(&d),
                        is_open.clone(),
                    ));
                }
            }
        });
        Tap {
            port,
            up,
            down,
            open,
        }
    }

    /// End the link, and refuse every new one until [`Tap::mend`].
    fn cut(&self) {
        self.open.send_replace(false);
    }

    fn mend(&self) {
        self.open.send_replace(true);
    }

    /// Every frame the satellite sent up, verbatim.
    fn sent(&self) -> Vec<String> {
        self.up.lock().unwrap().clone()
    }

    /// Every frame the primary sent down, verbatim.
    fn received(&self) -> Vec<String> {
        self.down.lock().unwrap().clone()
    }

    /// Every card that went up, in order.
    fn cards(&self) -> Vec<Value> {
        self.sent()
            .iter()
            .map(|f| serde_json::from_str::<Value>(f).expect("a JSON frame"))
            .filter(|f| f["msg"]["type"] == CARD)
            .collect()
    }

    /// Wait until the newest card that went up says `state`.
    async fn card_says(&self, state: &str) {
        Rig::wait_until(&format!("a card that says {state} to go up"), || {
            self.cards()
                .last()
                .is_some_and(|c| c["msg"]["auto"]["state"] == state)
        })
        .await;
    }
}

async fn relay(
    sock: TcpStream,
    primary_port: u16,
    up: Arc<Mutex<Vec<String>>>,
    down: Arc<Mutex<Vec<String>>>,
    mut open: tokio::sync::watch::Receiver<bool>,
) {
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
    let mut auth = None;
    let accepted = tokio_tungstenite::accept_hdr_async(sock, |req: &Request, resp: Response| {
        auth = req.headers().get("Authorization").cloned();
        Ok(resp)
    })
    .await;
    let Ok(sat) = accepted else { return };
    let mut req = format!("ws://127.0.0.1:{primary_port}/")
        .into_client_request()
        .unwrap();
    if let Some(auth) = auth {
        req.headers_mut().insert("Authorization", auth);
    }
    let Ok((primary, _)) = tokio_tungstenite::connect_async(req).await else {
        return;
    };
    let (mut to_sat, mut from_sat) = sat.split();
    let (mut to_primary, mut from_primary) = primary.split();
    loop {
        tokio::select! {
            r = open.changed() => if r.is_err() || !*open.borrow_and_update() { return },
            m = from_sat.next() => {
                let Some(Ok(m)) = m else { return };
                if let Message::Text(t) = &m {
                    up.lock().unwrap().push(t.clone());
                } else if !m.is_close() {
                    continue;
                }
                if to_primary.send(m).await.is_err() { return }
            }
            m = from_primary.next() => {
                let Some(Ok(m)) = m else { return };
                if let Message::Text(t) = &m {
                    down.lock().unwrap().push(t.clone());
                } else if !m.is_close() {
                    continue;
                }
                if to_sat.send(m).await.is_err() { return }
            }
        }
    }
}

// ── a satellite with auto mode ────────────────────────────────────────────────

struct AutoSat {
    name: String,
    c: Canaries,
    sat: Sat,
    app: App,
    auto: Arc<PerriAuto>,
    engine: Arc<PerriEngine>,
    gh: FakeGh,
    clock: Arc<StillClock>,
    tap: Tap,
    state_root: PathBuf,
    _runner: Arc<PerriRunner>,
    _queue: tokio::sync::watch::Sender<Option<nostromo::data::perri_queue::PrQueueSnapshot>>,
}

/// Enrol `name` on the primary and start a Mac with auto mode dialling it
/// (through a tap), "Perri from devices" on, and GitHub having said whose token
/// it has.
async fn join_auto(primary: &Rig, name: &str, egress: Egress) -> AutoSat {
    let c = Canaries::new();
    let token = primary
        .registry
        .redeem_with_egress(
            name,
            DeviceKind::Satellite,
            Some(SatelliteAdmin::Full),
            Some(egress),
            None,
        )
        .expect("a satellite record")
        .token;
    let gh = FakeGh::start(&c).await;
    let tap = Tap::start(primary.ws_port).await;
    let clock = StillClock::new();

    let tmp = TempDir::new().unwrap();
    let state_root = tmp.path().join("state");
    for d in ["state", "scratch", "projects"] {
        std::fs::create_dir_all(tmp.path().join(d)).unwrap();
    }
    let auto = PerriAuto::open(PerriAutoDeps {
        state_root: state_root.clone(),
        host: c.mac.clone(),
        egress: HostEgress::of_uplink(Some(egress)),
        perri_enabled: true,
        clock: Arc::clone(&clock) as Arc<dyn Clock>,
    });
    let credential: TokenSource = Arc::new(|| Some("fake-credential".to_string()));
    let mut cfg = EngineConfig::new(gh.uri.clone(), credential, None);
    cfg.gate = Arc::clone(&auto) as _;
    let store = Arc::new(DecisionStore::open(&state_root, name));
    let engine = PerriEngine::new(store, cfg);
    auto.attach_engine(&engine);
    let (queue_tx, queue_rx) =
        tokio::sync::watch::channel(Some(perri_fakes::queue_of(vec![perri_fakes::item(1)])));
    auto.attach_queue(queue_rx.clone());
    engine.reconcile_on_start(TEN_SECONDS).await;
    let runner = PerriRunner::open(RunnerDeps {
        host: perri_fakes::FakeHost::new(Some(tmp.path().join("projects")))
            as Arc<dyn PerriRunHost>,
        preflight: Arc::new(perri_fakes::FakePreflight::default()) as Arc<dyn Preflight>,
        engine: Arc::clone(&engine),
        queue: queue_rx,
        state_root: state_root.clone(),
        scratch_root: Some(tmp.path().join("scratch")),
        projects_dir: Some(tmp.path().join("projects")),
        config: PerriRunConfig::default(),
        denials: Arc::new(DenyCounter::default()),
    });

    let broker = ApprovalBroker::new(
        AuditLog::open(&tmp.path().join("approvals")).unwrap(),
        BrokerParts {
            probe: Arc::new(|| Box::new(NoTmux)),
            settings: Arc::new(NoRules),
            ..BrokerParts::system()
        },
    );
    let mut mgr = SessionManager::with_store_path(tmp.path().join("ids.json"));
    mgr.configure_approvals(broker.clone());
    mgr.configure_perri_decisions(Arc::clone(&engine));
    mgr.configure_perri_auto(Arc::clone(&auto));
    mgr.configure_perri_run(Arc::clone(&runner));
    let session_mgr = Arc::new(Mutex::new(mgr));
    let decisions = Arc::new(Mutex::new(DecisionRegistry::new()));
    let socket = tmp.path().join("sat.sock");
    let perri = tmp.path().join("perri");
    let server = Server::bind(
        &socket,
        Arc::clone(&session_mgr),
        perri.clone(),
        Arc::clone(&decisions),
        Arc::new(FakePeerVerifier::always_app()),
        false,
        nostromo::terminal::TerminalManager::in_memory(),
    )
    .expect("bind the satellite's socket");
    server.device_perri().configure(true, None);
    auto.attach_device_switch(server.device_perri().subscribe());
    auto.spawn().expect("the service starts");
    let token_path = tmp.path().join("uplink-token");
    nostromo::uplink_cli::write_token(&token_path, &token).unwrap();
    server.bind_uplink(
        setup_with(
            name,
            format!("ws://127.0.0.1:{}", tap.port),
            token_path,
            egress,
            true,
            None,
        ),
        tmp.path().join("tag-key"),
        Arc::clone(&session_mgr),
        perri,
        Arc::clone(&decisions),
    );
    Rig::wait_until("the uplink to be admitted", || {
        primary.hub.router().is_connected(name)
    })
    .await;
    Rig::wait_until("GitHub to say whose token it is", || {
        auto.state().state != AutoStatus::Unavailable
    })
    .await;
    let app = App::connect(&socket).await;
    AutoSat {
        name: name.to_string(),
        c,
        sat: Sat {
            server,
            socket,
            session_mgr,
            broker,
            decisions,
            tmp,
        },
        app,
        auto,
        engine,
        gh,
        clock,
        tap,
        state_root,
        _runner: runner,
        _queue: queue_tx,
    }
}

impl AutoSat {
    fn status(&self) -> AutoStatus {
        self.auto.state().state
    }

    /// `perri_auto_set` from the operator app, exactly as given.
    async fn set(
        &mut self,
        enabled: bool,
        reconfirm: bool,
        nonce: Option<String>,
    ) -> (Option<AutoState>, Option<AutoSetError>) {
        let rid = request_id();
        self.app
            .send(&ClientMsg::PerriAutoSet {
                request_id: rid.clone(),
                enabled,
                reconfirm,
                scope_digest: enabled.then(|| self.auto.state().scope_digest),
                operator_nonce: nonce,
            })
            .await;
        let answer = self
            .app
            .next_matching(
                "the answer to perri_auto_set",
                |m| matches!(m, ServerMsg::PerriAutoState { request_id: Some(r), .. } if *r == rid),
            )
            .await;
        match answer {
            ServerMsg::PerriAutoState { auto, error, .. } => (auto, error),
            _ => unreachable!(),
        }
    }

    /// The person at this Mac turns it on.
    async fn arm_at_mac(&mut self) {
        let nonce = Some(self.app.nonce.clone());
        let (state, error) = self.set(true, false, nonce).await;
        assert_eq!(error, None);
        assert_eq!(state.expect("a state").state, AutoStatus::On);
    }

    async fn off_at_mac(&mut self) {
        let (state, error) = self.set(false, false, None).await;
        assert_eq!(error, None);
        assert_eq!(state.expect("a state").state, AutoStatus::Off);
    }

    /// Record a decision as `perri.propose_decision` does; its id.
    fn propose(&self, d: NewDecision) -> String {
        self.engine.store().propose(d).expect("recorded").id
    }

    /// Propose PR `number + n` and wait until auto mode has posted it and said so.
    async fn post(&self, n: u64) {
        let before = self.auto.state().posts_since_armed;
        let id = self.propose(self.c.decision(n));
        let start = std::time::Instant::now();
        while self.auto.state().posts_since_armed != before + 1 {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "auto mode did not post the review: {:#?}\n{:#?}\n{:#?}",
                self.auto.state(),
                self.engine.store().get(&id),
                self.auto.log(None, 200),
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn audit_path(&self) -> PathBuf {
        self.state_root.join("perri-auto-audit.jsonl")
    }

    fn audit(&self) -> Vec<AuditRow> {
        raw_log(&self.audit_path())
            .lines()
            .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
            .collect()
    }

    /// The audit's rows about `event`.
    fn audited(&self, event: AuditEvent) -> Vec<AuditRow> {
        self.audit()
            .into_iter()
            .filter(|r| r.event == event)
            .collect()
    }

    fn activity(&self) -> Vec<ActivityEntry> {
        entries_of(&sat_log(&self.sat))
    }
}

// ── devices ───────────────────────────────────────────────────────────────────

/// A paired device of `kind`, connected, on Watch (the View tier).
async fn device_of(primary: &Rig, name: &str, kind: DeviceKind) -> Phone {
    let r = primary
        .registry
        .redeem(name, kind, None, None)
        .expect("a device record");
    let mut conn = primary.device(&r.token, &[], vec![]).await;
    let first = conn
        .next_matching("the first Act state", |m| as_state(m).is_some())
        .await;
    assert_eq!(as_state(&first).unwrap().tier, ActTier::Watch);
    Phone {
        id: r.device_id,
        name: r.name,
        token: r.token,
        conn,
    }
}

fn card_of<'a>(m: &'a ServerMsg, host: &str) -> Option<&'a AutoCard> {
    match m {
        ServerMsg::PerriAutoStatus {
            host: Some(h),
            auto,
        } if h == host => Some(auto),
        _ => None,
    }
}

/// The next card of `host` this device is sent that `pred` accepts.
async fn card_where(
    conn: &mut Conn,
    host: &str,
    what: &str,
    pred: impl Fn(&AutoCard) -> bool,
) -> AutoCard {
    let m = within(conn, TEN_SECONDS, what, |m| {
        card_of(m, host).is_some_and(&pred)
    })
    .await;
    card_of(&m, host).unwrap().clone()
}

async fn card_in(conn: &mut Conn, host: &str, state: AutoStatus) -> AutoCard {
    card_where(conn, host, &format!("a card of {host} in {state:?}"), |c| {
        c.state == state
    })
    .await
}

/// A phone's off: unsigned, and with no word of its own about who it is.
fn off_msg(host: &str) -> (String, ClientMsg) {
    let id = fresh_action_id();
    let msg = off_again(host, &id);
    (id, msg)
}

fn off_again(host: &str, action_id: &str) -> ClientMsg {
    ClientMsg::DevicePerriAutoOff {
        host: host.into(),
        action_id: action_id.into(),
        device_name: None,
    }
}

/// A device's signed arm or keep-on for `host`, made now, under the digest of
/// the rules this build has.
fn auto_msg(key: &DeviceKey, device_id: &str, host: &str, op: AutoOp) -> (String, ClientMsg) {
    let id = fresh_action_id();
    let digest = nostromo::perri_auto::scope_digest(nostromo::perri_auto::AUTO_RULES_VERSION);
    let word = match op {
        AutoOp::Arm => "arm",
        _ => "reconfirm",
    };
    let proof = Signer::new(key, device_id).proof(
        "perri_auto",
        host,
        "perri",
        format!("{word}\n{digest}").as_bytes(),
        &id,
        real_now_ms(),
    );
    (
        id,
        ClientMsg::DeviceActPerriAuto {
            host: host.into(),
            op,
            scope_digest: digest,
            proof,
            extra: Default::default(),
        },
    )
}

/// The last word a device is told about action `id`.
async fn last_word(phone: &mut Phone, id: &str) -> Outcome {
    phone.story(id).await.pop().unwrap()
}

/// `(kind, name)` of who ended it.
fn ended_by(s: &AutoState) -> Option<(ByKind, String)> {
    s.ended_by.as_ref().map(|b| (b.kind, b.name.clone()))
}

// ── the work card's shape, written from the plan ──────────────────────────────

/// What a work Mac's card may say, field by field, written out here and not
/// asked of the daemon. Empty when `auto` keeps to it.
fn out_of_work_shape(auto: &Value) -> Vec<String> {
    let mut wrong = Vec::new();
    let word = |v: &Value, allowed: &[&str]| v.as_str().is_some_and(|w| allowed.contains(&w));
    let minute = |v: &Value| v.as_i64().is_some_and(|t| t >= 0 && t % 60_000 == 0);
    let by = |v: &Value| {
        v.as_object().is_some_and(|o| {
            o.len() == 2
                && o.get("name") == Some(&json!(""))
                && o.get("kind")
                    .is_some_and(|k| word(k, &["mac", "device", "local", "trip", "lapse"]))
        })
    };
    for (key, v) in auto.as_object().expect("a card is an object") {
        let ok = match key.as_str() {
            "state" => word(
                v,
                &[
                    "off",
                    "on",
                    "reconfirm_due",
                    "tripped",
                    "lapsed",
                    "unavailable",
                ],
            ),
            "why_unavailable" => word(v, &["perri_disabled", "no_login"]),
            "trip" => word(
                v,
                &[
                    "github_refused",
                    "github_rate_limited",
                    "outcome_unknown",
                    "repeated_failures",
                ],
            ),
            "lapse" => word(v, &["not_reconfirmed", "identity_changed", "rules_changed"]),
            "since_min" | "confirmed_min" | "reconfirm_due_min" | "lapses_min" | "ended_min"
            | "last_post_min" => minute(v),
            "armed_by" | "ended_by" => by(v),
            "posts_since_armed" => v.as_u64().is_some_and(|n| n <= 10_000),
            "rules_version" => v.as_u64().is_some(),
            "scope_digest" => v.as_str().is_some_and(|d| {
                d.len() == 43
                    && d.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            }),
            "device_arm" => v == "at_mac_only",
            _ => false,
        };
        if !ok {
            wrong.push(format!("{key}: {v}"));
        }
    }
    for key in [
        "state",
        "posts_since_armed",
        "rules_version",
        "scope_digest",
        "device_arm",
    ] {
        if auto.get(key).is_none() {
            wrong.push(format!("{key} is missing"));
        }
    }
    wrong
}

/// Everything the daemon writes on a WebSocket opened with `token` in `for_`:
/// whatever it lets the socket say or do, none of it assumed (a kind with no
/// WebSocket is closed). Hello, Subscribe and a Ping are offered.
async fn all_frames_served(port: u16, token: String, for_: Duration) -> Vec<Value> {
    let mut req = format!("ws://127.0.0.1:{port}/")
        .into_client_request()
        .unwrap();
    req.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
    );
    let Ok((mut ws, _)) = tokio_tungstenite::connect_async(req).await else {
        return Vec::new();
    };
    for msg in [
        Conn::hello(&[], false),
        Conn::subscribe(vec![]),
        ClientMsg::Ping,
    ] {
        let _ = ws
            .send(Message::Text(serde_json::to_string(&msg).unwrap()))
            .await;
    }
    let mut out = Vec::new();
    let end = Instant::now() + for_;
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        match tokio::time::timeout(left, ws.next()).await {
            Ok(Some(Ok(Message::Text(t)))) => out.push(serde_json::from_str(&t).unwrap()),
            Ok(Some(Ok(_))) => {}
            _ => break,
        }
    }
    out
}

fn is_card(v: &Value) -> bool {
    v["type"] == CARD
}

/// A drained broadcast channel, as JSON.
fn drained(rx: &mut tokio::sync::broadcast::Receiver<ServerMsg>) -> Vec<String> {
    use tokio::sync::broadcast::error::TryRecvError;
    let mut out = Vec::new();
    loop {
        match rx.try_recv() {
            Ok(m) => out.push(serde_json::to_string(&m).unwrap()),
            Err(TryRecvError::Lagged(_)) => continue,
            Err(_) => return out,
        }
    }
}

fn frame_type(frame: &str) -> String {
    serde_json::from_str::<Value>(frame)
        .ok()
        .and_then(|v| v["type"].as_str().map(str::to_owned))
        .unwrap_or_default()
}
