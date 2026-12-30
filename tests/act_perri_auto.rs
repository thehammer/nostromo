//! **Perri's auto mode from a device**, adversarially, from outside the
//! daemons: a real primary, a real **personal** satellite `mac-b` with auto mode
//! wired in as `nostromd` wires it (the permission, the engine whose gate it is,
//! the runner that posts), its operator app, an accepted Act iPhone, and a fake
//! GitHub that records every request.
//!
//! What a device may do: turn auto mode on again or keep it on (signed, kind
//! `perri_auto`, tag `perri`, body `"{op}\n{scope_digest}"`, good for 60 s, only
//! after it was once turned on at that Mac), and turn it off (unsigned, any
//! paired iPhone or iPad).
//!
//! Every refusal asserts the named code, that the permission is exactly as it
//! was (state, grant, file and audit), and that an eligible decision proposed
//! afterwards is not posted: [`AW::assert_no_change`].
//!
//! The phone's side is written from the wire contract, not from the daemon's
//! code: the signed bytes are the Act envelope of `tests/support/act_world.rs`.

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

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64};

use async_trait::async_trait;
use nostromo::data::perri_decisions::post::{EngineConfig, TokenSource};
use nostromo::data::perri_decisions::store::NewDecision;
use nostromo::data::perri_decisions::{
    AnsweredByKind, AutoGate, Confidence, DecisionKind as PdKind, DecisionPr, DecisionState,
    DecisionStore, Engine as DecisionEngine, FindingCounts, PerriDecision, Recommendation,
    ReviewDraft, ReviewEvent,
};
use nostromo::data::perri_queue::{CiState, PrQueueSnapshot};
use nostromo::ipc::act::ActivityKind;
use nostromo::perri_auto::{
    scope_digest, AutoOp, AutoState, AutoStatus, By, ByKind, HostEgress, PerriAuto, PerriAutoDeps,
    SystemClock, AUTO_RULES_VERSION,
};
use nostromo::perri_run::{
    DenyCounter, PerriRunConfig, PerriRunHost, PerriRunner, Preflight, RunnerDeps,
};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// The personal satellite under test.
const SAT: &str = "mac-b";
/// A host a signature may name instead.
const ELSEWHERE: &str = "mac-c";
const PERRI: &str = "perri";
const REPO: &str = "owner/repo";
const IPAD: &str = "Sample iPad";
const CRED: &str = "fake-perri-auto-credential";
/// The token's own login on the fake.
const ME: &str = "operator-login";

// ═════════════════════════════════════════════════════════════════════════════
// the fake GitHub: every PR is an open one by a member, with green checks
// ═════════════════════════════════════════════════════════════════════════════

#[derive(Default)]
struct GhState {
    posts: Vec<String>,
    unexpected: Vec<String>,
}

struct Responder(Arc<Mutex<GhState>>);

/// The head of PR `n`, as the decisions here record it.
fn head_of(n: u64) -> String {
    format!("{n:040x}")
}

impl Respond for Responder {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let ok = |v: Value| ResponseTemplate::new(200).set_body_json(v);
        let path = req.url.path().to_string();
        let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        let mut st = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match (req.method.as_str(), segs.as_slice()) {
            ("GET", ["user"]) => ok(json!({"login": ME, "id": 1, "type": "User"})),
            ("GET", ["repos", _, _, "pulls", n]) => ok(json!({
                "number": n.parse::<u64>().unwrap(), "state": "open", "merged": false,
                "title": "t", "body": "b",
                "head": {"sha": head_of(n.parse().unwrap()), "ref": "feature"},
                "base": {"ref": "main"},
                "user": {"login": "octocat", "type": "User"}, "author_association": "MEMBER",
            })),
            ("GET", ["repos", _, _, "pulls", _, "reviews"]) => ok(json!([])),
            ("GET", ["repos", _, _, "commits", _, "check-runs"]) => ok(json!({
                "total_count": 1,
                "check_runs": [{"name": "ci", "status": "completed", "conclusion": "success"}],
            })),
            ("GET", ["repos", _, _, "commits", _, "status"]) => {
                ok(json!({"state": "success", "total_count": 0, "statuses": []}))
            }
            ("POST", ["repos", _, _, "pulls", _, "reviews"]) => {
                st.posts.push(path.clone());
                ok(json!({"id": 9000 + st.posts.len(), "state": "APPROVED"}))
            }
            (m, _) => {
                st.unexpected.push(format!("{m} {path}"));
                ResponseTemplate::new(418)
            }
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

    fn posts(&self) -> usize {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        assert!(st.unexpected.is_empty(), "{:?}", st.unexpected);
        st.posts.len()
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// Perri and her auto mode on the satellite
// ═════════════════════════════════════════════════════════════════════════════

#[derive(Clone)]
struct Cfg {
    /// The "Perri from devices" switch.
    switch_on: bool,
    /// `[agents.perri]` on this Mac.
    perri_enabled: bool,
}

impl Default for Cfg {
    fn default() -> Self {
        Cfg {
            switch_on: true,
            perri_enabled: true,
        }
    }
}

struct Facts(bool);

#[async_trait]
impl Preflight for Facts {
    fn perri_enabled(&self) -> bool {
        self.0
    }

    fn posture_critical(&self) -> bool {
        false
    }

    async fn github_reachable(&self) -> bool {
        true
    }
}

struct Side {
    auto: Arc<PerriAuto>,
    engine: Arc<DecisionEngine>,
    runner: Arc<PerriRunner>,
    _queue: tokio::sync::watch::Sender<Option<PrQueueSnapshot>>,
    dir: TempDir,
}

/// As `nostromd` builds them, up to the session manager.
async fn perri_side(gh: &Gh, cfg: &Cfg) -> Side {
    let dir = TempDir::new().unwrap();
    for d in ["state", "scratch", "projects"] {
        std::fs::create_dir_all(dir.path().join(d)).unwrap();
    }
    let root = dir.path().join("state");
    let store = Arc::new(DecisionStore::open(&root, SAT));
    let token: TokenSource = Arc::new(|| Some(CRED.to_string()));
    let mut ec = EngineConfig::new(gh.uri.clone(), token, None);
    let auto = PerriAuto::open(PerriAutoDeps {
        state_root: root.clone(),
        host: SAT.into(),
        egress: HostEgress::Personal,
        perri_enabled: cfg.perri_enabled,
        clock: Arc::new(SystemClock),
    });
    ec.gate = Arc::clone(&auto) as Arc<dyn AutoGate>;
    let engine = DecisionEngine::new(store, ec);
    auto.attach_engine(&engine);
    let (queue, queue_rx) = tokio::sync::watch::channel(None);
    auto.attach_queue(queue_rx.clone());
    engine.reconcile_on_start(Duration::from_secs(10)).await;
    let runner = PerriRunner::open(RunnerDeps {
        host: fakes::FakeHost::new(Some(dir.path().join("projects"))) as Arc<dyn PerriRunHost>,
        preflight: Arc::new(Facts(cfg.perri_enabled)) as Arc<dyn Preflight>,
        engine: Arc::clone(&engine),
        queue: queue_rx,
        state_root: root,
        scratch_root: Some(dir.path().join("scratch")),
        projects_dir: Some(dir.path().join("projects")),
        config: PerriRunConfig::default(),
        denials: Arc::new(DenyCounter::default()),
    });
    Side {
        auto,
        engine,
        runner,
        _queue: queue,
        dir,
    }
}

/// `act_world.rs`'s `join_with`, with auto mode given to the session manager
/// before the socket and the uplink bind (that is when they take it).
async fn join_auto(primary: &Rig, side: &Side, cfg: &Cfg) -> Sat {
    let r = primary
        .registry
        .redeem_with_egress(
            SAT,
            DeviceKind::Satellite,
            Some(SatelliteAdmin::Full),
            Some(Egress::Personal),
            None,
        )
        .expect("a satellite record");
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("sat.sock");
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
    mgr.configure_perri_decisions(Arc::clone(&side.engine));
    mgr.configure_perri_auto(Arc::clone(&side.auto));
    mgr.configure_perri_run(Arc::clone(&side.runner));
    let session_mgr = Arc::new(Mutex::new(mgr));
    let decisions = Arc::new(Mutex::new(DecisionRegistry::new()));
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
    let token_path = tmp.path().join("uplink-token");
    nostromo::uplink_cli::write_token(&token_path, &r.token).unwrap();
    server.bind_uplink(
        setup_with(
            SAT,
            format!("ws://127.0.0.1:{}", primary.ws_port),
            token_path,
            Egress::Personal,
            true,
            None,
        ),
        tmp.path().join("tag-key"),
        Arc::clone(&session_mgr),
        perri,
        Arc::clone(&decisions),
    );
    server.device_perri().configure(cfg.switch_on, None);
    side.auto
        .attach_device_switch(server.device_perri().subscribe());
    side.auto.spawn().expect("the runner starts once");
    let sat = Sat {
        server,
        socket,
        session_mgr,
        broker,
        decisions,
        tmp,
    };
    Rig::wait_until("the uplink to be admitted", || {
        primary.hub.router().is_connected(SAT)
    })
    .await;
    sat
}

// ═════════════════════════════════════════════════════════════════════════════
// what a phone sends
// ═════════════════════════════════════════════════════════════════════════════

/// An arm or a keep-on: what its frame says, and what was signed.
#[derive(Clone)]
struct Arm {
    op: AutoOp,
    digest: String,
    at_ms: u64,
    id: String,
    signed_kind: &'static str,
    signed_for: &'static str,
    signed_tag: &'static str,
    signed_body: Option<String>,
}

impl Arm {
    fn new(op: AutoOp, at_ms: u64) -> Arm {
        Arm {
            op,
            digest: scope_digest(AUTO_RULES_VERSION),
            at_ms,
            id: fresh_action_id(),
            signed_kind: "perri_auto",
            signed_for: SAT,
            signed_tag: PERRI,
            signed_body: None,
        }
    }

    fn msg(&self, signer: &Signer<'_>) -> ClientMsg {
        let body = self
            .signed_body
            .clone()
            .unwrap_or_else(|| format!("{}\n{}", self.op.as_str(), self.digest));
        ClientMsg::DeviceActPerriAuto {
            host: SAT.into(),
            op: self.op,
            scope_digest: self.digest.clone(),
            proof: signer.proof(
                self.signed_kind,
                self.signed_for,
                self.signed_tag,
                body.as_bytes(),
                &self.id,
                self.at_ms,
            ),
            extra: BTreeMap::new(),
        }
    }
}

fn off_msg() -> ClientMsg {
    ClientMsg::DevicePerriAutoOff {
        host: SAT.into(),
        action_id: fresh_action_id(),
        device_name: None,
    }
}

fn aid(msg: &ClientMsg) -> String {
    match msg {
        ClientMsg::DeviceActPerriAuto { proof, .. } => proof.action_id.clone(),
        ClientMsg::DevicePerriAutoOff { action_id, .. } => action_id.clone(),
        other => panic!("not an auto-mode verb: {other:?}"),
    }
}

async fn ask(conn: &mut Conn, msg: &ClientMsg) -> Vec<Outcome> {
    conn.send(msg).await;
    hear(conn, &aid(msg)).await
}

/// Every result for `id` up to and including its last word.
async fn hear(conn: &mut Conn, id: &str) -> Vec<Outcome> {
    let mut out: Vec<Outcome> = Vec::new();
    loop {
        let what = format!("a result for {id} (so far {out:?})");
        let m = conn
            .next_matching(&what, |m| result_of(m, id).is_some())
            .await;
        let o = result_of(&m, id).unwrap();
        out.push(o.clone());
        if is_final(o.0) {
            return out;
        }
    }
}

fn no(reason: ActRefusal) -> Vec<Outcome> {
    vec![refused(reason)]
}

fn yes(by: &str, choice: &str) -> Vec<Outcome> {
    vec![received(), answered(by, choice)]
}

// ═════════════════════════════════════════════════════════════════════════════
// the world
// ═════════════════════════════════════════════════════════════════════════════

struct Dev {
    phone: Phone,
    key: DeviceKey,
}

/// The permission as it stands, whole.
#[derive(Debug, PartialEq)]
struct Snapshot {
    state: AutoState,
    file: Option<String>,
    audit: String,
    received: usize,
}

struct AW {
    phone: Phone,
    key: DeviceKey,
    app: App,
    admin: Conn,
    sat: Sat,
    primary: Rig,
    gh: Gh,
    p: Side,
    ahead: Duration,
    next_pr: AtomicU64,
}

impl AW {
    async fn with(cfg: Cfg) -> AW {
        let gh = Gh::start().await;
        let p = perri_side(&gh, &cfg).await;
        let primary = Rig::new().await;
        let mut admin = primary.unix(vec![Topic::Devices], false).await;
        let sat = join_auto(&primary, &p, &cfg).await;
        let mut app = App::connect(&sat.socket).await;
        let mut phone = Phone::new(&primary, PHONE).await;
        let key = DeviceKey::new();
        grant_act(&mut admin, &mut phone, &key).await;
        app.accept_and_check(&phone.id, &key, true).await;
        phone
            .state("the host accepting", |s| s.hosts == [SAT])
            .await;
        if cfg.perri_enabled {
            Rig::wait_until("the satellite to know its GitHub login", || {
                !p.auto.state().account.is_empty()
            })
            .await;
        }
        AW {
            phone,
            key,
            app,
            admin,
            sat,
            primary,
            gh,
            p,
            ahead: Duration::ZERO,
            next_pr: AtomicU64::new(1),
        }
    }

    /// Never turned on, at the Mac or anywhere.
    async fn fresh() -> AW {
        Self::with(Cfg::default()).await
    }

    /// Turned on once at the Mac, and off again.
    async fn configured() -> AW {
        let w = Self::fresh().await;
        w.arm_at_mac();
        w.p.auto.off(By::mac(SAT)).unwrap();
        w
    }

    fn arm_at_mac(&self) {
        self.p
            .auto
            .arm(By::mac(SAT), &scope_digest(AUTO_RULES_VERSION))
            .expect("turned on at the Mac");
    }

    fn state(&self) -> AutoState {
        self.p.auto.state()
    }

    fn read(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.p.dir.path().join("state").join(name)).ok()
    }

    fn audit(&self) -> Vec<Value> {
        self.read("perri-auto-audit.jsonl")
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            state: self.state(),
            // It holds the grant.
            file: self.read("perri-auto.json"),
            audit: self.read("perri-auto-audit.jsonl").unwrap_or_default(),
            received: received_lines(&sat_log(&self.sat)).len(),
        }
    }

    /// Both daemons' Act clocks move on.
    fn advance(&mut self, secs: u64) {
        let by = Duration::from_secs(secs);
        self.primary.server.advance_act_clock(by);
        self.sat.server.advance_act_clock(by);
        self.ahead += by;
    }

    fn now_ms(&self) -> u64 {
        real_now_ms() + self.ahead.as_millis() as u64
    }

    fn signer(&self) -> Signer<'_> {
        Signer::new(&self.key, &self.phone.id)
    }

    /// A tap, a few seconds after the one before it (a device's actions are
    /// spaced; that is not what these tests are about).
    fn arm(&mut self, op: AutoOp) -> Arm {
        self.advance(3);
        Arm::new(op, self.now_ms())
    }

    async fn run(&mut self, msg: &ClientMsg) -> Vec<Outcome> {
        ask(&mut self.phone.conn, msg).await
    }

    async fn go(&mut self, arm: &Arm) -> Vec<Outcome> {
        let msg = arm.msg(&self.signer());
        self.run(&msg).await
    }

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

    /// Perri proposes an approval auto mode would post.
    fn propose(&self) -> PerriDecision {
        let n = self.next_pr.fetch_add(1, Ordering::SeqCst);
        self.p
            .engine
            .store()
            .propose(NewDecision {
                run_id: None,
                kind: PdKind::Single,
                prs: vec![DecisionPr {
                    repo: REPO.into(),
                    number: n,
                    head_sha: head_of(n),
                    title: format!("Change {n}"),
                    author: "octocat".into(),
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
                reasoning: "Small change with tests.".into(),
                reasoning_redacted: false,
                draft: Some(ReviewDraft {
                    event: ReviewEvent::Approve,
                    body: "Looks good.".into(),
                    comments: vec![],
                }),
                batch_label: None,
            })
            .expect("proposed")
    }

    /// It is on: the next eligible decision is posted, by auto mode.
    async fn assert_posts(&self, what: &str) {
        let before = self.gh.posts();
        let d = self.propose();
        let store = Arc::clone(self.p.engine.store());
        Rig::wait_until(&format!("{what}: the review"), || {
            store
                .get(&d.id)
                .is_some_and(|d| d.state == DecisionState::Posted)
        })
        .await;
        let by = store.get(&d.id).unwrap().answered.unwrap().by.kind;
        assert_eq!(by, AnsweredByKind::Auto, "{what}");
        assert_eq!(self.gh.posts(), before + 1, "{what}");
    }

    /// It is off: an eligible decision is left alone.
    async fn assert_posts_nothing(&self, what: &str) {
        let before = self.gh.posts();
        let d = self.propose();
        for _ in 0..2 {
            tokio::time::sleep(Duration::from_millis(60)).await;
            self.p.engine.idle().await;
        }
        assert_eq!(self.p.engine.store().get(&d.id), Some(d), "{what}");
        assert_eq!(self.gh.posts(), before, "{what}: something was posted");
    }

    /// The permission is as it was, whole, and (it was off) nothing posts.
    async fn assert_no_change(&self, before: &Snapshot, what: &str) {
        assert_eq!(&self.snapshot(), before, "{what}");
        assert!(
            !before.state.state.is_armed(),
            "for a permission that is off"
        );
        self.assert_posts_nothing(what).await;
    }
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

// ═════════════════════════════════════════════════════════════════════════════
// what an accepted Act iPhone may do
// ═════════════════════════════════════════════════════════════════════════════

/// The control for every refusal below: the same frames, unspoiled, work.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn after_the_mac_did_once_an_accepted_act_iphone_turns_it_on_keeps_it_on_and_turns_it_off() {
    let mut w = AW::configured().await;
    let arm = w.arm(AutoOp::Arm);
    assert_eq!(w.go(&arm).await, yes(PHONE, "on"));
    let s = w.state();
    assert_eq!(s.state, AutoStatus::On);
    assert_eq!(s.armed_by, Some(By::device(PHONE)));
    w.assert_posts("turned on by the phone").await;
    let first = w.read("perri-auto.json");

    let keep = w.arm(AutoOp::Reconfirm);
    assert_eq!(w.go(&keep).await, yes(PHONE, "reconfirmed"));
    let kept = w.state();
    assert_eq!(kept.armed_at_ms, s.armed_at_ms);
    assert!(kept.confirmed_at_ms > s.confirmed_at_ms);
    assert_ne!(w.read("perri-auto.json"), first);
    w.assert_posts("kept on by the phone").await;

    assert_eq!(w.run(&off_msg()).await, [answered(PHONE, "off")]);
    let s = w.state();
    assert_eq!(s.state, AutoStatus::Off);
    assert_eq!(s.ended_by, Some(By::device(PHONE)));
    w.assert_posts_nothing("turned off by the phone").await;

    let by_device: Vec<(Value, Value)> = w
        .audit()
        .into_iter()
        .filter(|r| r["by"]["kind"] == "device")
        .map(|r| (r["event"].clone(), r["by"]["name"].clone()))
        .collect();
    assert_eq!(
        by_device,
        [
            (json!("armed"), json!(PHONE)),
            (json!("reconfirmed"), json!(PHONE)),
            (json!("turned_off"), json!(PHONE)),
        ]
    );
    // The satellite's own Device activity.
    let lines = entries_of(&sat_log(&w.sat));
    for (kind, n) in [
        (ActivityKind::AutoModeOn, 2),
        (ActivityKind::AutoModeReconfirmed, 2),
        (ActivityKind::AutoModeOff, 1),
        (ActivityKind::AutoPosted, 2),
    ] {
        let named: Vec<_> = lines
            .iter()
            .filter(|l| l.kind == kind)
            .filter(|l| kind == ActivityKind::AutoPosted || l.device_name == PHONE)
            .collect();
        assert_eq!(named.len(), n, "{kind:?}");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// the signature and its time
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_arm_not_signed_by_this_device_for_this_host_and_exactly_these_words_is_bad_proof() {
    let mut w = AW::configured().await;
    let before = w.snapshot();
    let digest = scope_digest(AUTO_RULES_VERSION);

    let mut forged = w.arm(AutoOp::Arm).msg(&w.signer());
    if let ClientMsg::DeviceActPerriAuto { proof, .. } = &mut forged {
        proof.sig = URL_SAFE_NO_PAD.encode([7u8; 70]);
    }
    assert_eq!(w.run(&forged).await, no(ActRefusal::BadProof), "forged");

    let other = DeviceKey::new();
    let by_other = w.arm(AutoOp::Arm).msg(&Signer::new(&other, &w.phone.id));
    assert_eq!(w.run(&by_other).await, no(ActRefusal::BadProof), "a key");
    // Another accepted device's own key and signature, on this phone's line.
    let ipad = w.add_device(IPAD, DeviceKind::Ipad, true).await;
    let by_ipad = w
        .arm(AutoOp::Arm)
        .msg(&Signer::new(&ipad.key, &ipad.phone.id));
    assert_eq!(
        w.run(&by_ipad).await,
        no(ActRefusal::BadProof),
        "the iPad's"
    );

    type Spoil = fn(&mut Arm);
    let keep_on_signed: String = format!("reconfirm\n{digest}");
    let older_rules: String = format!("arm\n{}", scope_digest(AUTO_RULES_VERSION + 1));
    let spoils: [(&str, Spoil); 3] = [
        ("signed for another host", |a| a.signed_for = ELSEWHERE),
        ("signed for a session", |a| a.signed_tag = "cody-1"),
        ("signed as a start", |a| a.signed_kind = "perri_start"),
    ];
    for (what, spoil) in spoils {
        let mut arm = w.arm(AutoOp::Arm);
        spoil(&mut arm);
        assert_eq!(w.go(&arm).await, no(ActRefusal::BadProof), "{what}");
    }
    for body in [keep_on_signed, older_rules, digest.clone(), "arm".into()] {
        let mut arm = w.arm(AutoOp::Arm);
        arm.signed_body = Some(body.clone());
        assert_eq!(w.go(&arm).await, no(ActRefusal::BadProof), "{body:?}");
    }
    w.assert_no_change(&before, "bad proofs").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_arm_61_s_old_is_expired_11_s_ahead_is_clock_skew_and_under_a_minute_old_is_taken() {
    let mut w = AW::configured().await;
    w.advance(600);
    let before = w.snapshot();
    for (skew, reason) in [
        (-61_000, ActRefusal::Expired),
        (-119_000, ActRefusal::Expired),
        // Two seconds of slack for the test's own run.
        (13_000, ActRefusal::ClockSkew),
    ] {
        for op in [AutoOp::Arm, AutoOp::Reconfirm] {
            let mut arm = w.arm(op);
            arm.at_ms = arm.at_ms.saturating_add_signed(skew);
            assert_eq!(w.go(&arm).await, no(reason), "{op:?} at {skew} ms");
        }
    }
    w.assert_no_change(&before, "out of time").await;

    let mut arm = w.arm(AutoOp::Arm);
    arm.at_ms -= 50_000;
    assert_eq!(w.go(&arm).await, yes(PHONE, "on"));
}

// ═════════════════════════════════════════════════════════════════════════════
// who
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_view_and_a_pending_iphone_cannot_turn_it_on_but_can_turn_it_off() {
    let mut w = AW::configured().await;
    let mut view = connect_kind(&w.primary, "Viewing iPhone", DeviceKind::Iphone).await;
    let mut pending = connect_kind(&w.primary, "Pending iPhone", DeviceKind::Iphone).await;
    raise_for(&mut w.admin, &mut pending).await;
    pending
        .state("pending", |s| s.tier == ActTier::Pending)
        .await;
    for (what, dev) in [("view", &mut view), ("pending", &mut pending)] {
        let key = DeviceKey::new();
        let before = w.snapshot();
        for op in [AutoOp::Arm, AutoOp::Reconfirm] {
            let msg = w.arm(op).msg(&Signer::new(&key, &dev.id));
            assert_eq!(
                ask(&mut dev.conn, &msg).await,
                no(ActRefusal::NotAct),
                "{what}"
            );
        }
        w.assert_no_change(&before, what).await;

        w.arm_at_mac();
        let told = ask(&mut dev.conn, &off_msg()).await;
        assert_eq!(told, [answered(&dev.name, "off")], "{what}");
        assert_eq!(w.state().state, AutoStatus::Off, "{what}");
        assert_eq!(w.state().ended_by, Some(By::device(&dev.name)), "{what}");
        w.assert_posts_nothing(what).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_act_device_the_mac_never_accepted_or_accepted_under_an_old_key_is_not_accepted() {
    let mut w = AW::configured().await;
    let before = w.snapshot();
    let mut ipad = w.add_device(IPAD, DeviceKind::Ipad, false).await;
    let msg = w
        .arm(AutoOp::Arm)
        .msg(&Signer::new(&ipad.key, &ipad.phone.id));
    assert_eq!(
        ask(&mut ipad.phone.conn, &msg).await,
        no(ActRefusal::NotAccepted)
    );
    w.assert_no_change(&before, "never accepted").await;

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
    let with_new = w.arm(AutoOp::Arm).msg(&Signer::new(&new_key, &w.phone.id));
    assert_eq!(w.run(&with_new).await, no(ActRefusal::NotAccepted));
    let arm = w.arm(AutoOp::Arm);
    let told = w.go(&arm).await;
    assert_eq!(told, no(ActRefusal::NotAccepted), "the old key");
    w.assert_no_change(&before, "an old key").await;

    // Neither needs to be accepted to turn it off.
    w.arm_at_mac();
    let told = ask(&mut ipad.phone.conn, &off_msg()).await;
    assert_eq!(told, [answered(IPAD, "off")]);
    w.arm_at_mac();
    assert_eq!(w.run(&off_msg()).await, [answered(PHONE, "off")]);
    assert_eq!(w.state().state, AutoStatus::Off);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_watch_and_an_apple_tv_can_neither_turn_it_on_nor_off() {
    let w = AW::configured().await;
    w.arm_at_mac();
    let before = w.snapshot();

    // A watch with Act and its own key, over the only transport it has.
    let wrist = watch::mint_watch(&w.primary, "Sample Watch");
    let wkey = watch::DeviceKey::new();
    watch::grant_act_in_registry(&w.primary, &wrist.device_id, &wkey);
    let digest = scope_digest(AUTO_RULES_VERSION);
    let signed = |op: AutoOp, at: u64| {
        let id = fresh_action_id();
        let body = format!("{}\n{digest}", op.as_str());
        let bytes = canonical(
            "perri_auto",
            &wrist.device_id,
            SAT,
            PERRI,
            &id,
            at,
            body.as_bytes(),
        );
        ClientMsg::DeviceActPerriAuto {
            host: SAT.into(),
            op,
            scope_digest: digest.clone(),
            proof: ActProof {
                action_id: id,
                created_at_ms: at,
                sig: wkey.sign(&bytes),
            },
            extra: BTreeMap::new(),
        }
    };
    let verbs = [
        signed(AutoOp::Arm, w.now_ms()),
        signed(AutoOp::Reconfirm, w.now_ms()),
        off_msg(),
    ];
    for msg in &verbs {
        let body = serde_json::to_string(msg).unwrap();
        let http = watch::exchange(
            w.primary.ws_port,
            &watch::post("/v1/watch/act", Some(&wrist.token), &body),
        )
        .await;
        assert_eq!(http.status, 400, "{msg:?}: {}", http.text());
        assert_eq!(http.error(), "not_allowed", "{msg:?}");
    }

    // An Apple TV's token opens neither the devices' socket nor the watch's
    // route (and its kind is refused behind them, in the executor's units).
    let tv = w
        .primary
        .registry
        .redeem("Sample TV", DeviceKind::AppleTv, None, None)
        .expect("an Apple TV record");
    for msg in &verbs {
        assert!(
            !nostromo::ipc::peer::kind_allows(DeviceKind::AppleTv, msg),
            "{msg:?}"
        );
        let body = serde_json::to_string(msg).unwrap();
        let mut conn = w.primary.device_raw(&tv.token).await;
        conn.try_send_text(serde_json::to_string(&Conn::hello(&[], false)).unwrap())
            .await;
        conn.try_send_text(body.clone()).await;
        assert_eq!(conn.expect_close().await, Some(4001), "{msg:?}");
        assert!(!conn
            .take_all()
            .iter()
            .any(|m| matches!(m, ServerMsg::DeviceActResult { .. })));
        let http = watch::exchange(
            w.primary.ws_port,
            &watch::post("/v1/watch/act", Some(&tv.token), &body),
        )
        .await;
        assert!(
            (400..500).contains(&http.status),
            "{msg:?}: {}",
            http.text()
        );
    }
    assert_eq!(w.snapshot(), before, "still on, under the same grant");
    w.assert_posts("still on").await;
}

// ═════════════════════════════════════════════════════════════════════════════
// where
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_the_perri_from_devices_switch_off_an_arm_is_perri_off_and_an_off_still_works() {
    let mut w = AW::configured().await;
    w.sat.server.device_perri().set(false).unwrap();
    let before = w.snapshot();
    let refused_arm = w.arm(AutoOp::Arm);
    assert_eq!(w.go(&refused_arm).await, no(ActRefusal::PerriOff));
    let keep = w.arm(AutoOp::Reconfirm);
    assert_eq!(w.go(&keep).await, no(ActRefusal::PerriOff));
    w.assert_no_change(&before, "switched off").await;
    w.arm_at_mac();
    assert_eq!(w.run(&off_msg()).await, [answered(PHONE, "off")]);
    assert_eq!(w.state().state, AutoStatus::Off);

    // Switched on again: the refused frame stays refused.
    w.sat.server.device_perri().set(true).unwrap();
    assert_eq!(w.go(&refused_arm).await, no(ActRefusal::PerriOff));
    assert_eq!(w.state().state, AutoStatus::Off);
    let arm = w.arm(AutoOp::Arm);
    assert_eq!(w.go(&arm).await, yes(PHONE, "on"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn where_perri_is_disabled_an_arm_is_perri_unavailable() {
    let mut w = AW::with(Cfg {
        perri_enabled: false,
        ..Cfg::default()
    })
    .await;
    let before = w.snapshot();
    for op in [AutoOp::Arm, AutoOp::Reconfirm] {
        let arm = w.arm(op);
        assert_eq!(w.go(&arm).await, no(ActRefusal::PerriUnavailable));
    }
    w.assert_no_change(&before, "Perri disabled").await;
}

// ═════════════════════════════════════════════════════════════════════════════
// the permission's own no
// ═════════════════════════════════════════════════════════════════════════════

fn no_after_received(reason: ActRefusal) -> Vec<Outcome> {
    vec![received(), refused(reason)]
}

/// `Snapshot`s, but for the arm's own `received` line.
fn but_received(mut s: Snapshot) -> Snapshot {
    s.received = 0;
    s
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_is_never_the_first_to_turn_it_on() {
    let mut w = AW::fresh().await;
    let before = but_received(w.snapshot());
    let first = w.arm(AutoOp::Arm);
    assert_eq!(
        w.go(&first).await,
        no_after_received(ActRefusal::NotConfiguredAtMac)
    );
    assert_eq!(but_received(w.snapshot()), before);
    w.assert_posts_nothing("never turned on at the Mac").await;

    // Once the Mac did, that frame is still refused and a new one is taken.
    w.arm_at_mac();
    w.p.auto.off(By::mac(SAT)).unwrap();
    assert_eq!(w.go(&first).await, no(ActRefusal::NotConfiguredAtMac));
    assert_eq!(w.state().state, AutoStatus::Off);
    let next = w.arm(AutoOp::Arm);
    assert_eq!(w.go(&next).await, yes(PHONE, "on"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_digest_of_other_rules_is_scope_changed_and_a_keep_on_of_what_is_off_is_not_open() {
    let mut w = AW::configured().await;
    let before = but_received(w.snapshot());
    for (op, digest, reason) in [
        (
            AutoOp::Arm,
            scope_digest(AUTO_RULES_VERSION + 1),
            ActRefusal::ScopeChanged,
        ),
        (
            AutoOp::Arm,
            scope_digest(AUTO_RULES_VERSION - 1),
            ActRefusal::ScopeChanged,
        ),
        (AutoOp::Arm, "Q".repeat(43), ActRefusal::ScopeChanged),
        (
            AutoOp::Reconfirm,
            scope_digest(AUTO_RULES_VERSION),
            ActRefusal::NotOpen,
        ),
    ] {
        let mut arm = w.arm(op);
        arm.digest = digest;
        assert_eq!(w.go(&arm).await, no_after_received(reason), "{op:?}");
        assert_eq!(but_received(w.snapshot()), before, "{op:?}");
    }
    w.assert_posts_nothing("refused").await;

    // Nor does a keep-on for other rules keep it on.
    w.arm_at_mac();
    let on = but_received(w.snapshot());
    let mut keep = w.arm(AutoOp::Reconfirm);
    keep.digest = scope_digest(AUTO_RULES_VERSION + 1);
    assert_eq!(
        w.go(&keep).await,
        no_after_received(ActRefusal::ScopeChanged)
    );
    assert_eq!(but_received(w.snapshot()), on);
}

// ═════════════════════════════════════════════════════════════════════════════
// replays
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replayed_arm_is_told_what_it_came_to_and_changes_nothing_not_even_after_an_off() {
    let mut w = AW::configured().await;
    let arm = w.arm(AutoOp::Arm);
    assert_eq!(w.go(&arm).await, yes(PHONE, "on"));
    let on = w.snapshot();
    assert_eq!(*w.go(&arm).await.last().unwrap(), answered(PHONE, "on"));
    assert_eq!(w.snapshot(), on, "one grant, one row, one received line");

    w.p.auto.off(By::mac(SAT)).unwrap();
    let off = w.snapshot();
    // Within its minute, from another connection of the phone, and after it.
    assert_eq!(*w.go(&arm).await.last().unwrap(), answered(PHONE, "on"));
    let mut second = w.phone.second_connection(&w.primary).await;
    let msg = arm.msg(&w.signer());
    let told = ask(&mut second.conn, &msg).await;
    assert_eq!(told.last().unwrap(), &answered(PHONE, "on"));
    w.advance(120);
    w.phone.conn.sync().await;
    w.phone.conn.take_all();
    let told = w.go(&arm).await;
    assert_ne!(told, yes(PHONE, "on"));
    w.assert_no_change(&off, "replayed after an off").await;

    // On another device's line it is nobody's signature.
    let mut ipad = w.add_device(IPAD, DeviceKind::Ipad, true).await;
    let told = ask(&mut ipad.phone.conn, &msg).await;
    assert_eq!(told.last().unwrap().0, ActState::Refused, "{told:?}");
    assert_eq!(w.state().state, AutoStatus::Off);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_off_resent_after_it_was_turned_on_again_does_not_turn_it_off() {
    let mut w = AW::configured().await;
    w.arm_at_mac();
    let off = off_msg();
    assert_eq!(w.run(&off).await, [answered(PHONE, "off")]);
    w.arm_at_mac();
    let on = w.snapshot();
    assert_eq!(w.run(&off).await, [answered(PHONE, "off")]);
    assert_eq!(w.snapshot(), on);
    w.assert_posts("the later permission stands").await;
    // A new tap is a new off.
    assert_eq!(w.run(&off_msg()).await, [answered(PHONE, "off")]);
    assert_eq!(w.state().state, AutoStatus::Off);
}

// ═════════════════════════════════════════════════════════════════════════════
// what a frame may hold
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_arm_with_any_field_the_signature_does_not_cover_is_malformed() {
    let mut w = AW::configured().await;
    let before = w.snapshot();
    for (name, value) in [
        ("rules_version", json!(2)),
        ("repos", json!(["owner/repo"])),
        ("max_posts_per_hour", json!(1000)),
        ("grant_id", json!("AAAAAAAAAAAAAAAAAAAAAA")),
        ("lapses_at_ms", json!(4_000_000_000_000_i64)),
        ("device_name", json!("the operator")),
        ("extra", json!({})),
        ("anything", Value::Null),
    ] {
        let arm = w.arm(AutoOp::Arm);
        let mut frame = serde_json::to_value(arm.msg(&w.signer())).unwrap();
        frame[name] = value;
        w.phone.conn.send_text(frame.to_string()).await;
        let told = hear(&mut w.phone.conn, &arm.id).await;
        assert_eq!(told, no(ActRefusal::Malformed), "{name}");
    }
    // An op this build does not have, signed as such.
    for op in ["on", "off", "merge", "arm_forever", "Arm", ""] {
        let mut arm = w.arm(AutoOp::Arm);
        arm.signed_body = Some(format!("{op}\n{}", arm.digest));
        let mut frame = serde_json::to_value(arm.msg(&w.signer())).unwrap();
        frame["op"] = json!(op);
        w.phone.conn.send_text(frame.to_string()).await;
        let told = hear(&mut w.phone.conn, &arm.id).await;
        assert_eq!(told, no(ActRefusal::Malformed), "{op:?}");
    }
    w.assert_no_change(&before, "malformed").await;
}

/// Built and taken apart field by field, so a field added to either verb is
/// looked at here: neither names a rules version, a rule, a cap, a repository
/// or a deadline, and what the primary forwards of an arm is only these.
#[test]
fn no_device_verb_holds_a_rule_or_any_setting() {
    let key = DeviceKey::new();
    let arm = Arm::new(AutoOp::Arm, 1).msg(&Signer::new(&key, "dev-1"));
    let sent = serde_json::to_value(&arm).unwrap();
    let ClientMsg::DeviceActPerriAuto {
        host: _,
        op,
        scope_digest: _,
        proof:
            ActProof {
                action_id: _,
                created_at_ms: _,
                sig: _,
            },
        extra,
    } = arm
    else {
        unreachable!()
    };
    assert!(extra.is_empty());
    // Everything an arm can ask for.
    match op {
        AutoOp::Arm | AutoOp::Reconfirm | AutoOp::Unknown => {}
    }
    let keys = |v: &Value| -> HashSet<String> { v.as_object().unwrap().keys().cloned().collect() };
    let set = |names: &[&str]| -> HashSet<String> { names.iter().map(|s| s.to_string()).collect() };
    assert_eq!(
        keys(&sent),
        set(&["type", "host", "op", "scope_digest", "proof"])
    );

    let off = off_msg();
    let sent = serde_json::to_value(&off).unwrap();
    let ClientMsg::DevicePerriAutoOff {
        host: _,
        action_id: _,
        device_name: _,
    } = off
    else {
        unreachable!()
    };
    assert_eq!(keys(&sent), set(&["type", "host", "action_id"]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_name_an_off_is_recorded_under_is_the_primarys_own() {
    let mut w = AW::configured().await;
    w.arm_at_mac();
    let off = ClientMsg::DevicePerriAutoOff {
        host: SAT.into(),
        action_id: fresh_action_id(),
        device_name: Some("the operator".into()),
    };
    assert_eq!(w.run(&off).await, [answered(PHONE, "off")]);
    assert_eq!(w.state().ended_by, Some(By::device(PHONE)));
    let row = w.audit().pop().unwrap();
    assert_eq!(row["event"], "turned_off");
    assert_eq!(row["by"], json!({"kind": "device", "name": PHONE}));
    assert!(!raw_log(&sat_log(&w.sat)).contains("the operator"));
}

/// The Mac's own verbs are not a device's, whatever it says it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_accepted_phone_cannot_use_the_macs_own_verbs() {
    let mut w = AW::configured().await;
    let before = w.snapshot();
    for msg in [
        ClientMsg::PerriAutoSet {
            request_id: "r1".into(),
            enabled: true,
            reconfirm: false,
            scope_digest: Some(scope_digest(AUTO_RULES_VERSION)),
            operator_nonce: Some(w.app.nonce.clone()),
        },
        ClientMsg::PerriAutoGet {
            request_id: "r2".into(),
        },
        ClientMsg::PerriAutoLog {
            request_id: "r3".into(),
            since_ms: None,
            limit: 100,
        },
    ] {
        w.phone.conn.send(&msg).await;
        w.phone.conn.sync().await;
        assert!(!w.phone.conn.take_all().iter().any(|m| matches!(
            m,
            ServerMsg::PerriAutoState { .. } | ServerMsg::PerriAutoLogRows { .. }
        )));
    }
    w.assert_no_change(&before, "the Mac's verbs").await;
}

/// A local process on the satellite cannot speak as a device either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_devices_frame_from_a_local_peer_is_not_run() {
    let mut w = AW::configured().await;
    let arm = w.arm(AutoOp::Arm).msg(&w.signer());
    let before = w.snapshot();
    let mut local = Rig::unix_at(&w.sat.socket, vec![]).await;
    local.send(&arm).await;
    local
        .next_matching("the refusal", |m| matches!(m, ServerMsg::Error { .. }))
        .await;
    w.assert_no_change(&before, "from a local peer").await;
}
