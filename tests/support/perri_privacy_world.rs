// Shared by tests/perri_device_privacy.rs through `include!`, after
// `support/act_world.rs` (whose satellite, phone, key and operator-app helpers
// it uses as they are; that file is not changed). The including file declares
// `#[path = "support/ws_rig.rs"] mod rig; use rig::*;` and
// `#[path = "support/perri_run_fakes.rs"] mod perri_fakes;`.
//
// A personal satellite here is act_world's satellite with Perri wired the way
// nostromd wires her: a real `PerriRunner` over a real (in-memory) decision
// store and engine, a fake session host and preflight, configured on the
// session manager before the uplink is bound, so the relay holds the runner,
// the switch and the raw sensitive-tag registry exactly as in production.

use nostromo::data::perri_decisions::device::{PerriDecisionCard, ReviewWithheld};
use nostromo::data::perri_decisions::post::EngineConfig;
use nostromo::data::perri_decisions::store::NewDecision;
use nostromo::data::perri_decisions::{
    Answer, Confidence, DecisionKind as PerriKind, DecisionStore, Engine as PerriEngine, FindingCounts,
    InlineComment, Recommendation, ReviewDraft, ReviewEvent, Side,
};
use nostromo::perri_run::{DenyCounter, PerriRunConfig, PerriRunHost, PerriRunner, Preflight, RunnerDeps, StartedBy};

/// The tag both Perri verbs are signed for.
const PERRI_SIGN_TAG: &str = "perri";

// ── canaries ──────────────────────────────────────────────────────────────────

/// One canary: unique per scenario and per field, assembled at run time (the
/// literal is not in any source file). Dots, not hyphens, between its parts,
/// so no run of it looks like a token to any redactor.
fn canary(field: &str) -> String {
    let id = uuid::Uuid::new_v4().simple().to_string();
    ["can", "ary.", field, ".", &id[..8], ".", &id[8..16]].concat()
}

/// Every canary of one scenario.
#[derive(Clone)]
struct Canaries {
    /// The unprotected decision's reasoning: on its card, and nowhere else.
    reasoning: String,
    /// Its draft: only in the eligible device's `perri_review_text`.
    body: String,
    comment: String,
    path: String,
    /// The protected decision's: never off the Mac.
    p_reasoning: String,
    p_body: String,
    p_comment: String,
    p_path: String,
    /// The run's transcript: never off the Mac.
    transcript: String,
}

impl Canaries {
    fn new() -> Self {
        Self {
            reasoning: canary("reasoning"),
            body: canary("body"),
            comment: canary("comment"),
            path: canary("path"),
            p_reasoning: canary("preasoning"),
            p_body: canary("pbody"),
            p_comment: canary("pcomment"),
            p_path: canary("ppath"),
            transcript: canary("transcript"),
        }
    }

    /// The unprotected draft's text.
    fn draft(&self) -> Vec<&str> {
        vec![&self.body, &self.comment, &self.path]
    }

    /// The protected decision's reasoning and draft.
    fn protected(&self) -> Vec<&str> {
        vec![&self.p_reasoning, &self.p_body, &self.p_comment, &self.p_path]
    }

    /// What no card, broadcast, publish, replay or log may ever carry.
    fn never_on_a_card(&self) -> Vec<&str> {
        let mut v = self.draft();
        v.extend(self.protected());
        v.push(&self.transcript);
        v
    }

    /// Every canary.
    fn all(&self) -> Vec<&str> {
        let mut v = self.never_on_a_card();
        v.push(&self.reasoning);
        v
    }
}

// ── a satellite with Perri ────────────────────────────────────────────────────

struct PerriSat {
    sat: Sat,
    runner: Arc<PerriRunner>,
    engine: Arc<PerriEngine>,
    fake: Arc<perri_fakes::FakeHost>,
    projects: PathBuf,
    /// The queue's sender: it lives as long as the runner reads it.
    _queue: tokio::sync::watch::Sender<Option<nostromo::data::perri_queue::PrQueueSnapshot>>,
}

fn perri_engine(host: &str) -> Arc<PerriEngine> {
    let store = Arc::new(DecisionStore::in_memory(host));
    let mut cfg = EngineConfig::new(
        "http://127.0.0.1:9".into(),
        Arc::new(|| None::<String>),
        None,
    );
    cfg.phi_repos = vec!["admin-portal".into()];
    PerriEngine::new(store, cfg)
}

/// act_world's `start_with`, with Perri wired before the uplink is bound and
/// the "Perri from devices" switch set to `switch_on`.
fn start_perri_sat(url: String, token: &str, name: &str, egress: Egress, switch_on: bool) -> PerriSat {
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("sat.sock");
    let broker = ApprovalBroker::new(
        AuditLog::open(&tmp.path().join("approvals")).unwrap(),
        BrokerParts {
            probe: Arc::new(|| Box::new(NoTmux)),
            settings: Arc::new(NoRules),
            timeout: nostromo::approvals::broker::APPROVAL_TIMEOUT,
            ..BrokerParts::system()
        },
    );
    let mut mgr = SessionManager::with_store_path(tmp.path().join("ids.json"));
    mgr.configure_approvals(broker.clone());

    let run_dir = tmp.path().join("perri-run");
    for d in ["state", "scratch", "projects"] {
        std::fs::create_dir_all(run_dir.join(d)).unwrap();
    }
    let projects = run_dir.join("projects");
    let engine = perri_engine(name);
    let (queue_tx, queue_rx) = tokio::sync::watch::channel(Some(perri_fakes::queue_of(vec![
        perri_fakes::item(1),
        perri_fakes::item_in(perri_fakes::PHI_REPO, 2),
        perri_fakes::item(3),
    ])));
    let fake = perri_fakes::FakeHost::new(Some(projects.clone()));
    let runner = PerriRunner::open(RunnerDeps {
        host: Arc::clone(&fake) as Arc<dyn PerriRunHost>,
        preflight: Arc::new(perri_fakes::FakePreflight::default()) as Arc<dyn Preflight>,
        engine: Arc::clone(&engine),
        queue: queue_rx,
        state_root: run_dir.join("state"),
        scratch_root: Some(run_dir.join("scratch")),
        projects_dir: Some(projects.clone()),
        config: PerriRunConfig::default(),
        denials: Arc::new(DenyCounter::default()),
    });
    mgr.configure_perri_decisions(Arc::clone(&engine));
    mgr.configure_perri_run(Arc::clone(&runner));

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
    server.device_perri().configure(switch_on, None);
    let token_path = tmp.path().join("uplink-token");
    nostromo::uplink_cli::write_token(&token_path, token).unwrap();
    server.bind_uplink(
        setup_with(name, url, token_path, egress, true, None),
        tmp.path().join("tag-key"),
        Arc::clone(&session_mgr),
        perri,
        Arc::clone(&decisions),
    );
    PerriSat {
        sat: Sat {
            server,
            socket,
            session_mgr,
            broker,
            decisions,
            tmp,
        },
        runner,
        engine,
        fake,
        projects,
        _queue: queue_tx,
    }
}

/// Enrol `name` on the primary and start a Perri satellite dialing it.
async fn join_perri(primary: &Rig, name: &str, egress: Egress, switch_on: bool) -> PerriSat {
    let r = primary
        .registry
        .redeem_with_egress(
            name,
            DeviceKind::Satellite,
            Some(SatelliteAdmin::Full),
            Some(egress),
            None,
        )
        .expect("a satellite record");
    let sat = start_perri_sat(
        format!("ws://127.0.0.1:{}", primary.ws_port),
        &r.token,
        name,
        egress,
        switch_on,
    );
    Rig::wait_until("the uplink to be admitted", || {
        primary.hub.router().is_connected(name)
    })
    .await;
    sat
}

// ── the two decisions and the run ─────────────────────────────────────────────

fn new_decision(
    repo: &str,
    n: u64,
    reasoning: &str,
    body: &str,
    path: &str,
    comment: &str,
) -> NewDecision {
    NewDecision {
        run_id: None,
        kind: PerriKind::Single,
        prs: vec![perri_fakes::decision_pr(repo, n, &perri_fakes::sha('a'))],
        recommendation: Recommendation::RequestChanges,
        confidence: Confidence::High,
        checks_incomplete: false,
        denied_commands: 0,
        draft_secret: false,
        counts: FindingCounts {
            blocking: 1,
            minor: 0,
            nit: 0,
        },
        reasoning: format!("The retry has no backoff ({reasoning})."),
        reasoning_redacted: false,
        draft: Some(ReviewDraft {
            event: ReviewEvent::RequestChanges,
            body: format!("Please add a backoff. {body}"),
            comments: vec![InlineComment {
                path: format!("src/{path}.rs"),
                line: 3,
                side: Side::Right,
                body: format!("This loops forever: {comment}"),
            }],
        }),
        batch_label: None,
    }
}

/// Propose the unprotected and the protected decision; their ids.
fn propose_both(engine: &PerriEngine, c: &Canaries) -> (String, String) {
    let open = engine
        .store()
        .propose(new_decision(
            perri_fakes::REPO,
            1,
            &c.reasoning,
            &c.body,
            &c.path,
            &c.comment,
        ))
        .expect("the unprotected decision is recorded");
    let protected = engine
        .store()
        .propose(new_decision(
            perri_fakes::PHI_REPO,
            2,
            &c.p_reasoning,
            &c.p_body,
            &c.p_path,
            &c.p_comment,
        ))
        .expect("the protected decision is recorded");
    assert!(protected.prs[0].protected, "the PHI repo is protected");
    (open.id, protected.id)
}

/// Start a run as the Mac and write the transcript canary where `claude`
/// keeps the run session's transcript.
async fn start_run_with_transcript(s: &PerriSat, transcript_canary: &str) {
    let outcome = s.runner.start(StartedBy::mac(HOST)).await;
    assert!(
        matches!(outcome, nostromo::perri_run::StartOutcome::Started { .. }),
        "{outcome:?}"
    );
    let dir =
        nostromo::data::work::picks::transcript_dir_for(&s.projects, &s.fake.last_cwd());
    std::fs::create_dir_all(&dir).unwrap();
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("session.jsonl"))
        .unwrap();
    writeln!(
        f,
        "{}",
        json!({"type": "assistant", "message": {"content": [{"type": "text", "text": transcript_canary}]}})
    )
    .unwrap();
}

// ── reading frames ────────────────────────────────────────────────────────────

fn type_of(frame: &str) -> String {
    serde_json::from_str::<Value>(frame)
        .ok()
        .and_then(|v| v["type"].as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn host_of(frame: &str) -> Option<String> {
    serde_json::from_str::<Value>(frame)
        .ok()
        .and_then(|v| v["host"].as_str().map(str::to_owned))
}

fn of_type<'a>(frames: &'a [String], ty: &str) -> Vec<&'a String> {
    frames.iter().filter(|f| type_of(f) == ty).collect()
}

/// The frames that quote any of `needles` (each cut to 300 characters).
fn leaks(frames: &[String], needles: &[&str]) -> Vec<String> {
    frames
        .iter()
        .filter(|f| needles.iter().any(|n| f.contains(n)))
        .map(|f| f.chars().take(300).collect())
        .collect()
}

fn as_device_state(m: &ServerMsg) -> Option<(&str, &[PerriDecisionCard])> {
    match m {
        ServerMsg::PerriDeviceState {
            host: Some(h),
            decisions,
            ..
        } => Some((h.as_str(), decisions.as_slice())),
        _ => None,
    }
}

/// Wait for a `perri_device_state` from `host` that `pred` accepts.
async fn device_state_from(
    conn: &mut Conn,
    host: &str,
    pred: impl Fn(&ServerMsg) -> bool,
) -> ServerMsg {
    let host = host.to_string();
    within(
        conn,
        Duration::from_secs(10),
        "a perri_device_state",
        move |m| as_device_state(m).is_some_and(|(h, _)| h == host) && pred(m),
    )
    .await
}

fn json_of(frames: Vec<ServerMsg>) -> Vec<String> {
    frames
        .iter()
        .map(|m| serde_json::to_string(m).unwrap())
        .collect()
}

fn drain(rx: &mut tokio::sync::broadcast::Receiver<ServerMsg>) -> Vec<String> {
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

/// The last word on action `id` (anything after `received`).
async fn last_word(phone: &mut Phone, id: &str) -> Outcome {
    loop {
        let what = format!("a result for {id}");
        let m = within(&mut phone.conn, Duration::from_secs(10), &what, |m| {
            result_of(m, id).is_some()
        })
        .await;
        let outcome = result_of(&m, id).unwrap();
        if outcome.0 != ActState::Received {
            return outcome;
        }
    }
}

/// A signed `perri_decide` of `card` with `answer`, made now.
fn perri_decide(
    key: &DeviceKey,
    device_id: &str,
    card: &PerriDecisionCard,
    review_digest: &str,
    answer: Answer,
) -> (String, ClientMsg) {
    let id = fresh_action_id();
    let body = format!(
        "{}\n{}\n{review_digest}\n{}\n{}",
        card.id,
        card.card_digest,
        answer.as_str(),
        card.nonce
    );
    let proof = Signer::new(key, device_id).proof(
        "perri_decide",
        HOST,
        PERRI_SIGN_TAG,
        body.as_bytes(),
        &id,
        real_now_ms(),
    );
    (
        id,
        ClientMsg::DeviceActPerriDecide {
            host: HOST.into(),
            decision_id: card.id.clone(),
            card_digest: card.card_digest.clone(),
            review_digest: review_digest.to_string(),
            nonce: card.nonce.clone(),
            answer,
            proof,
        },
    )
}

/// A signed `perri_start`, made now.
fn perri_start(key: &DeviceKey, device_id: &str) -> (String, ClientMsg) {
    let id = fresh_action_id();
    let proof = Signer::new(key, device_id).proof(
        "perri_start",
        HOST,
        PERRI_SIGN_TAG,
        b"perri_start",
        &id,
        real_now_ms(),
    );
    (
        id,
        ClientMsg::DeviceActPerriStart {
            host: HOST.into(),
            proof,
        },
    )
}

fn read_msg(host: &str, decision_id: &str) -> ClientMsg {
    ClientMsg::PerriReviewRead {
        host: host.into(),
        decision_id: decision_id.into(),
    }
}

fn is_text_for(m: &ServerMsg, decision_id: &str) -> bool {
    matches!(m, ServerMsg::PerriReviewText { decision_id: d, .. } if d == decision_id)
}

/// Why a read's answer withholds the text (`None`: no answer, or a text).
fn withheld_of(m: &Option<ServerMsg>) -> Option<ReviewWithheld> {
    match m {
        Some(ServerMsg::PerriReviewText { withheld, .. }) => *withheld,
        _ => None,
    }
}

fn review_of(m: &Option<ServerMsg>) -> Option<ReviewDraft> {
    match m {
        Some(ServerMsg::PerriReviewText { review, .. }) => review.clone(),
        _ => None,
    }
}
