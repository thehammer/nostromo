//! Perri's auto mode on **the primary itself**: a Mac with no uplink that
//! phones pair with and whose own daemon has Perri set up. No satellite and no
//! uplink is here; a device's frame and the card go through the primary's own
//! path (`install_on_primary`), over a real WebSocket.
//!
//! What must hold there:
//!
//! * a paired iPhone, View or Act, is shown this Mac's card, and its off turns
//!   this Mac's auto mode off, once per tap;
//! * nothing a device signs turns it on or keeps it on: that is for the Mac
//!   (`device_arm` says `at_mac_only`);
//! * no other kind of device can do either.
//!
//! The daemon is wired in `nostromd`'s order over a temp dir, and GitHub is a
//! fake that counts the reviews it is sent.

#![recursion_limit = "512"]
#![allow(
    dead_code,
    unused_imports,
    clippy::result_large_err,
    clippy::too_many_arguments
)]

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;
#[path = "support/watch_rig.rs"]
mod watch;

include!("support/act_world.rs");

use std::collections::BTreeMap;
use std::sync::atomic::AtomicU64;

use nostromo::data::perri_decisions::post::{EngineConfig, TokenSource};
use nostromo::data::perri_decisions::store::NewDecision;
use nostromo::data::perri_decisions::{
    AutoGate, Confidence, DecisionKind as PdKind, DecisionPr, DecisionState, DecisionStore,
    Engine as DecisionEngine, FindingCounts, PerriDecision, Recommendation, ReviewDraft,
    ReviewEvent,
};
use nostromo::data::perri_queue::CiState;
use nostromo::ipc::act::ActivityKind;
use nostromo::ipc::device_hub::DeviceHub;
use nostromo::ipc::devices::DeviceRegistry;
use nostromo::perri_auto::{
    scope_digest, AutoCard, AutoOp, AutoState, AutoStatus, By, DeviceArm, HostEgress, PerriAuto,
    PerriAutoDeps, SystemClock, AUTO_RULES_VERSION,
};
use tokio::net::TcpListener;
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// The primary's own name.
const MAC: &str = "mac-a";
const CRED: &str = "fake-perri-auto-credential";

// ═════════════════════════════════════════════════════════════════════════════
// the fake GitHub: every PR is an open one by a member, with green checks
// ═════════════════════════════════════════════════════════════════════════════

#[derive(Clone, Default)]
struct Gh {
    posts: Arc<AtomicU64>,
    unexpected: Arc<Mutex<Vec<String>>>,
}

fn head_of(n: u64) -> String {
    format!("{n:040x}")
}

impl Respond for Gh {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let ok = |v: Value| ResponseTemplate::new(200).set_body_json(v);
        let path = req.url.path().to_string();
        let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        match (req.method.as_str(), segs.as_slice()) {
            ("GET", ["user"]) => ok(json!({"login": "operator-login", "id": 1, "type": "User"})),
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
                let n = self.posts.fetch_add(1, Ordering::SeqCst);
                ok(json!({"id": 9001 + n, "state": "APPROVED"}))
            }
            (m, _) => {
                self.unexpected.lock().unwrap().push(format!("{m} {path}"));
                ResponseTemplate::new(418)
            }
        }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// the primary, with Perri of its own
// ═════════════════════════════════════════════════════════════════════════════

struct Primary {
    // Dropped first: the server uses what follows.
    server: Server,
    admin: Conn,
    ws_port: u16,
    registry: Arc<DeviceRegistry>,
    auto: Arc<PerriAuto>,
    engine: Arc<DecisionEngine>,
    session_mgr: Arc<Mutex<SessionManager>>,
    gh: Gh,
    next_pr: AtomicU64,
    _github: MockServer,
    tmp: TempDir,
}

/// The permission as it stands, whole, with every line written about it.
#[derive(Debug, PartialEq)]
struct Snapshot {
    state: AutoState,
    /// It holds the grant.
    file: Option<String>,
    audit: Vec<Value>,
    lines: Vec<ActivityEntry>,
}

impl Primary {
    /// Up, its own auto mode off, and never turned on here.
    async fn start() -> Primary {
        install_log_capture();
        let gh = Gh::default();
        let github = MockServer::start().await;
        Mock::given(any())
            .respond_with(gh.clone())
            .mount(&github)
            .await;
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("state");
        std::fs::create_dir_all(&root).unwrap();

        let auto = PerriAuto::open(PerriAutoDeps {
            state_root: root.clone(),
            host: MAC.into(),
            egress: HostEgress::Standalone,
            perri_enabled: true,
            clock: Arc::new(SystemClock),
        });
        let token: TokenSource = Arc::new(|| Some(CRED.to_string()));
        let mut ec = EngineConfig::new(github.uri(), token, None);
        ec.gate = Arc::clone(&auto) as Arc<dyn AutoGate>;
        let engine = DecisionEngine::new(Arc::new(DecisionStore::open(&root, MAC)), ec);
        auto.attach_engine(&engine);
        engine.reconcile_on_start(Duration::from_secs(10)).await;

        let mut mgr = SessionManager::with_store_path(tmp.path().join("ids.json"));
        mgr.configure_perri_decisions(Arc::clone(&engine));
        mgr.configure_perri_auto(Arc::clone(&auto));
        let session_mgr = Arc::new(Mutex::new(mgr));
        let decisions = Arc::new(Mutex::new(DecisionRegistry::new()));
        let perri = tmp.path().join("perri");
        let socket = tmp.path().join("primary.sock");
        let server = Server::bind(
            &socket,
            Arc::clone(&session_mgr),
            perri.clone(),
            Arc::clone(&decisions),
            Arc::new(FakePeerVerifier::always_app()),
            false,
            nostromo::terminal::TerminalManager::in_memory(),
        )
        .expect("bind the primary's socket");
        auto.attach_device_switch(server.device_perri().subscribe());
        auto.spawn().expect("the runner starts once");

        let ws = TcpListener::bind("127.0.0.1:0").await.expect("bind ws");
        let ws_port = ws.local_addr().unwrap().port();
        let registry =
            Arc::new(DeviceRegistry::load(tmp.path().join("devices.json")).expect("a registry"));
        let hub = DeviceHub::new(
            Arc::clone(&registry),
            Duration::from_secs(300),
            "127.0.0.1".into(),
            ws_port,
        );
        server.set_primary_decisions_scope(MAC.into(), vec![]);
        server.bind_ws(ws, hub, Arc::clone(&session_mgr), perri, decisions);
        // "Perri from devices" is on: `at_mac_only` is not for want of it.
        server.device_perri().configure(true, None);
        Rig::wait_until("the primary to know its GitHub login", || {
            !auto.state().account.is_empty()
        })
        .await;
        Primary {
            admin: Rig::unix_at(&socket, vec![Topic::Devices]).await,
            server,
            ws_port,
            registry,
            auto,
            engine,
            session_mgr,
            gh,
            next_pr: AtomicU64::new(1),
            _github: github,
            tmp,
        }
    }

    fn arm_at_mac(&self) {
        self.auto
            .arm(By::mac(MAC), &scope_digest(AUTO_RULES_VERSION))
            .expect("turned on at the Mac");
    }

    async fn socket_of(&self, token: &str) -> Conn {
        let mut conn = Conn::ws(self.ws_port, Some(token)).await;
        conn.handshake(&[], vec![], false).await;
        conn
    }

    /// A paired iPhone or iPad on View: no Act key.
    async fn view(&self, name: &str, kind: DeviceKind) -> Phone {
        let r = self
            .registry
            .redeem(name, kind, None, None)
            .expect("a device record");
        let mut conn = self.socket_of(&r.token).await;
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

    fn snapshot(&self) -> Snapshot {
        let read = |p: &str| std::fs::read_to_string(self.tmp.path().join(p)).ok();
        Snapshot {
            state: self.auto.state(),
            file: read("state/perri-auto.json"),
            audit: read("state/perri-auto-audit.jsonl")
                .unwrap_or_default()
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect(),
            lines: entries_of(&self.tmp.path().join("device-activity.jsonl"))
                .into_iter()
                .filter(|l| {
                    matches!(
                        l.kind,
                        ActivityKind::AutoModeOn
                            | ActivityKind::AutoModeReconfirmed
                            | ActivityKind::AutoModeOff
                    )
                })
                .collect(),
        }
    }

    /// Perri proposes an approval auto mode would post.
    fn propose(&self) -> PerriDecision {
        let n = self.next_pr.fetch_add(1, Ordering::SeqCst);
        self.engine
            .store()
            .propose(NewDecision {
                run_id: None,
                kind: PdKind::Single,
                prs: vec![DecisionPr {
                    repo: "owner/repo".into(),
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

    fn posts(&self) -> u64 {
        assert!(self.gh.unexpected.lock().unwrap().is_empty());
        self.gh.posts.load(Ordering::SeqCst)
    }

    /// It is on: the next eligible decision is posted.
    async fn assert_posts(&self, what: &str) {
        let before = self.posts();
        let id = self.propose().id;
        Rig::wait_until(&format!("{what}: the review"), || {
            self.engine
                .store()
                .get(&id)
                .is_some_and(|d| d.state == DecisionState::Posted)
        })
        .await;
        assert_eq!(self.posts(), before + 1, "{what}");
    }

    /// It is off: an eligible decision is left alone.
    async fn assert_posts_nothing(&self, what: &str) {
        let before = self.posts();
        let d = self.propose();
        for _ in 0..2 {
            tokio::time::sleep(Duration::from_millis(60)).await;
            self.engine.idle().await;
        }
        assert_eq!(self.engine.store().get(&d.id), Some(d), "{what}");
        assert_eq!(self.posts(), before, "{what}: something was posted");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// what a device sends and is sent
// ═════════════════════════════════════════════════════════════════════════════

fn off_as(action_id: &str) -> ClientMsg {
    ClientMsg::DevicePerriAutoOff {
        host: MAC.into(),
        action_id: action_id.into(),
        device_name: None,
    }
}

/// Send an off and read its one answer.
async fn off(conn: &mut Conn, action_id: &str) -> Outcome {
    conn.send(&off_as(action_id)).await;
    answer_to(conn, action_id).await
}

async fn answer_to(conn: &mut Conn, action_id: &str) -> Outcome {
    let m = conn
        .next_matching("the answer", |m| result_of(m, action_id).is_some())
        .await;
    result_of(&m, action_id).unwrap()
}

/// A well-signed arm or keep-on naming the primary, under the current rules.
fn signed(signer: &Signer<'_>, op: AutoOp) -> (String, ClientMsg) {
    let id = fresh_action_id();
    let digest = scope_digest(AUTO_RULES_VERSION);
    let body = format!("{}\n{digest}", op.as_str());
    let proof = signer.proof(
        "perri_auto",
        MAC,
        "perri",
        body.as_bytes(),
        &id,
        real_now_ms(),
    );
    let msg = ClientMsg::DeviceActPerriAuto {
        host: MAC.into(),
        op,
        scope_digest: digest,
        proof,
        extra: BTreeMap::new(),
    };
    (id, msg)
}

/// The primary's own card, as the device is next sent it in `state`.
async fn card(conn: &mut Conn, state: AutoStatus) -> AutoCard {
    let own = |m: &ServerMsg| match m {
        ServerMsg::PerriAutoStatus {
            host: Some(h),
            auto,
        } if h == MAC && auto.state == state => Some(auto.clone()),
        _ => None,
    };
    let m = conn
        .next_matching(&format!("{MAC}'s card, {state:?}"), |m| own(m).is_some())
        .await;
    own(&m).unwrap()
}

// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_view_iphone_is_shown_the_primarys_own_card_at_mac_only_on_connect_and_on_every_change() {
    let p = Primary::start().await;
    let mut phone = p.view(PHONE, DeviceKind::Iphone).await;
    let c = card(&mut phone.conn, AutoStatus::Off).await;
    assert_eq!(c.device_arm, DeviceArm::AtMacOnly);
    assert_eq!((c.since_min, c.armed_by), (None, None));

    // Still so once it was turned on here, with "Perri from devices" on.
    p.arm_at_mac();
    let c = card(&mut phone.conn, AutoStatus::On).await;
    assert_eq!(c.device_arm, DeviceArm::AtMacOnly);
    assert_eq!(c.armed_by, Some(By::mac(MAC)));
    assert_eq!(c.scope_digest, scope_digest(AUTO_RULES_VERSION));

    // One that connects later is shown how it stands.
    let mut ipad = p.view("Sample iPad", DeviceKind::Ipad).await;
    let c = card(&mut ipad.conn, AutoStatus::On).await;
    assert_eq!(c.device_arm, DeviceArm::AtMacOnly);

    off(&mut phone.conn, &fresh_action_id()).await;
    for conn in [&mut phone.conn, &mut ipad.conn] {
        let c = card(conn, AutoStatus::Off).await;
        assert_eq!(c.device_arm, DeviceArm::AtMacOnly);
        assert_eq!(c.ended_by, Some(By::device(PHONE)));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_view_iphones_off_for_the_primary_turns_it_off_with_one_activity_line_and_one_audit_row()
{
    let p = Primary::start().await;
    let mut phone = p.view(PHONE, DeviceKind::Iphone).await;
    p.arm_at_mac();
    p.assert_posts("turned on at the Mac").await;

    let id = fresh_action_id();
    assert_eq!(off(&mut phone.conn, &id).await, answered(PHONE, "off"));
    let now = p.snapshot();
    assert_eq!(now.state.state, AutoStatus::Off);
    assert_eq!(now.state.ended_by, Some(By::device(PHONE)));
    p.assert_posts_nothing("turned off by the phone").await;

    let off_rows: Vec<&Value> = now
        .audit
        .iter()
        .filter(|r| r["event"] == "turned_off")
        .collect();
    assert_eq!(off_rows.len(), 1, "{off_rows:?}");
    assert_eq!(off_rows[0]["by"], json!({"kind": "device", "name": PHONE}));

    let off_lines: Vec<&ActivityEntry> = now
        .lines
        .iter()
        .filter(|l| l.kind == ActivityKind::AutoModeOff)
        .collect();
    assert_eq!(off_lines.len(), 1, "{off_lines:?}");
    let line = off_lines[0];
    assert_eq!((&line.device_id, &line.action_id), (&phone.id, &id));
    assert_eq!(
        (line.device_name.as_str(), line.host.as_str()),
        (PHONE, MAC)
    );
    assert_eq!(line.result, Some(ActState::Answered));

    // Off already: the same answer, and nothing more is written.
    let again = off(&mut phone.conn, &fresh_action_id()).await;
    assert_eq!(again, answered(PHONE, "off"));
    assert_eq!(p.snapshot(), now);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_same_off_sent_again_is_answered_alike_and_a_permission_given_since_stands() {
    let p = Primary::start().await;
    let mut phone = p.view(PHONE, DeviceKind::Iphone).await;
    p.arm_at_mac();
    let id = fresh_action_id();
    let first = off(&mut phone.conn, &id).await;
    assert_eq!(first, answered(PHONE, "off"));

    p.arm_at_mac();
    let on = p.snapshot();
    assert_eq!(off(&mut phone.conn, &id).await, first);
    // From another connection of the same phone too.
    let mut later = p.socket_of(&phone.token).await;
    assert_eq!(off(&mut later, &id).await, first);
    assert_eq!(p.snapshot(), on, "same grant, nothing written");
    p.assert_posts("the later permission stands").await;

    // The id is the phone's own: an iPad's off under it is another off, and so
    // is the phone's next tap.
    let mut ipad = p.view("Sample iPad", DeviceKind::Ipad).await;
    let told = off(&mut ipad.conn, &id).await;
    assert_eq!(told, answered("Sample iPad", "off"));
    assert_eq!(p.auto.state().state, AutoStatus::Off);
    p.arm_at_mac();
    off(&mut phone.conn, &fresh_action_id()).await;
    assert_eq!(p.auto.state().state, AutoStatus::Off);
}

/// The phone has Act, and its signature is good for this very Mac: nothing but
/// the rule keeps it out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_act_iphones_signed_arm_or_keep_on_for_the_primary_is_host_unreachable_and_changes_nothing(
) {
    let mut p = Primary::start().await;
    let mut phone = p.view(PHONE, DeviceKind::Iphone).await;
    let key = DeviceKey::new();
    grant_act(&mut p.admin, &mut phone, &key).await;
    let signer = Signer::new(&key, &phone.id);

    // Never turned on; turned on here once and off again; on.
    for step in ["never on", "off", "on"] {
        match step {
            "off" => {
                p.arm_at_mac();
                p.auto.off(By::mac(MAC)).unwrap();
            }
            "on" => p.arm_at_mac(),
            _ => {}
        }
        let before = p.snapshot();
        for op in [AutoOp::Arm, AutoOp::Reconfirm] {
            let (id, msg) = signed(&signer, op);
            // Sent twice: the refusal is the same.
            for _ in 0..2 {
                phone.conn.send(&msg).await;
                let told = answer_to(&mut phone.conn, &id).await;
                assert_eq!(told, refused(ActRefusal::HostUnreachable), "{step}: {op:?}");
            }
            assert_eq!(p.snapshot(), before, "{step}: {op:?}");
        }
        match step {
            "on" => p.assert_posts(step).await,
            _ => p.assert_posts_nothing(step).await,
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_apple_tv_or_a_watch_cannot_turn_the_primarys_off() {
    let p = Primary::start().await;
    p.arm_at_mac();
    let before = p.snapshot();
    for kind in [DeviceKind::AppleTv, DeviceKind::Watch] {
        let r = p
            .registry
            .redeem("Sample device", kind, None, None)
            .expect("a device record");
        let id = fresh_action_id();
        let body = serde_json::to_string(&off_as(&id)).unwrap();

        // The devices' socket is not for it.
        let mut conn = Conn::ws(p.ws_port, Some(&r.token)).await;
        conn.try_send_text(serde_json::to_string(&Conn::hello(&[], false)).unwrap())
            .await;
        conn.try_send_text(body.clone()).await;
        assert_eq!(conn.expect_close().await, Some(4001), "{kind:?}");
        let heard = conn.take_all();
        assert!(
            !heard.iter().any(|m| result_of(m, &id).is_some()),
            "{kind:?}: {heard:?}"
        );
        // Nor does the watch's route take an off from it.
        let http = watch::exchange(
            p.ws_port,
            &watch::post("/v1/watch/act", Some(&r.token), &body),
        )
        .await;
        assert!(
            (400..500).contains(&http.status),
            "{kind:?}: {} {}",
            http.status,
            http.text()
        );
        assert_eq!(p.snapshot(), before, "{kind:?}");
    }
    p.assert_posts("still on").await;
}
