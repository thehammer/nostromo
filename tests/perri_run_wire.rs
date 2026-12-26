//! Perri's run on the local wire (`docs/perri-decisions.md`, "Runs"):
//!
//! * THE RUN WIRE and the three operator verbs as committed fixtures, built
//!   from the real serialiser (`tests/fixtures/perri_decisions/*perri-run*`;
//!   the Mac decodes these in its Swift tests), with the contract written out
//!   here independently of the daemon; a newer daemon's values decode as
//!   unknown;
//! * where the frames may go: local peers only, never a network peer, an uplink
//!   or the push engine; the three verbs refused for every network peer;
//! * the verbs over a real daemon socket: a start only from the verified Mac
//!   app with its connection's nonce; a stop from the app (a tightening) without
//!   one; the state only to the app.
//!
//! Regenerate the fixtures with
//! `UPDATE_GOLDEN=1 cargo test --test perri_run_wire`.

#![allow(dead_code)]

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;

#[path = "support/perri_run_fakes.rs"]
mod fakes;
use fakes::{by_mac, eventually, Setup, World};

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use chrono::{DateTime, TimeZone, Utc};
use nostromo::ipc::devices::SatelliteAdmin;
use nostromo::ipc::peer::{
    classify_server_msg, may_receive, outbound, redact_for_uplink_metadata, refuse_for_network,
    refused_for_network, satellite_allowed, PeerTrust, SensitiveTags, ServerClass,
};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg, FEATURE_PERRI_RUN};
use nostromo::perri_run::{
    PerriRunWire, RunFailure, RunState, StartResult, StartedBy, StarterKind, StopDetail,
    PERRI_RUN_TAG,
};
use serde_json::{json, Value};

// ═══ the fixtures ═════════════════════════════════════════════════════════════

/// The files this test commits (also listed in `tests/perri_decisions_wire.rs`,
/// which owns the directory).
const FILES: &[&str] = &[
    "server-perri-run-state.json",
    "server-perri-run-start-result.json",
    "client-perri-run-start.json",
];

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/perri_decisions")
}

fn updating() -> bool {
    std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1")
}

fn check<T: serde::Serialize>(name: &str, value: &T) {
    let mut want = serde_json::to_string_pretty(value).expect("serialise");
    want.push('\n');
    if updating() {
        std::fs::create_dir_all(dir()).unwrap();
        std::fs::write(dir().join(name), &want).unwrap_or_else(|e| panic!("write {name}: {e}"));
        return;
    }
    let have = std::fs::read_to_string(dir().join(name)).unwrap_or_else(|e| {
        panic!("{name} is missing ({e}); generate it with UPDATE_GOLDEN=1 cargo test --test perri_run_wire")
    });
    assert!(
        have == want,
        "{name} no longer matches what the daemon produces. If the wire change is intended, \
         regenerate with UPDATE_GOLDEN=1 and check the Swift fixture tests still pass.\n\
         --- committed:\n{have}\n--- produced:\n{want}"
    );
}

/// A fixed 22-character id (base64url alphabet) for a stable fixture.
fn fid(stem: &str) -> String {
    let id = format!("{stem:0<22}");
    assert_eq!(id.len(), 22, "{stem}");
    id
}

fn at(hour: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, hour, 0, 0).unwrap()
}

fn ms(hour: u32) -> i64 {
    at(hour).timestamp_millis()
}

fn run(
    stem: &str,
    state: RunState,
    failure: Option<RunFailure>,
    stop_detail: Option<StopDetail>,
) -> PerriRunWire {
    let ended = matches!(state, RunState::Done | RunState::Failed);
    PerriRunWire {
        run_id: fid(stem),
        state,
        failure,
        stop_detail,
        started_by: StartedBy::mac("sample-mac"),
        started_at_ms: ms(9),
        updated_at_ms: ms(10),
        ended_at_ms: ended.then(|| ms(10)),
        total: 12,
        reviewed: 7,
        decided: 5,
        left_for_host: if ended { 7 } else { 2 },
        waiting: 4,
    }
}

fn state_frame(request_id: Option<&str>, run: Option<PerriRunWire>) -> ServerMsg {
    ServerMsg::PerriRunState {
        request_id: request_id.map(str::to_owned),
        run,
    }
}

/// Every state, every failure, every stop detail (with `perri_stopped`), a
/// device's run and no run at all, by name.
fn state_frames() -> Vec<(String, ServerMsg)> {
    let mut out = vec![
        ("idle".to_string(), state_frame(Some("req-1"), None)),
        (
            "queued".into(),
            state_frame(
                Some("req-2"),
                Some(run("queued", RunState::Queued, None, None)),
            ),
        ),
        (
            "running".into(),
            state_frame(None, Some(run("running", RunState::Running, None, None))),
        ),
        (
            "done".into(),
            state_frame(None, Some(run("done", RunState::Done, None, None))),
        ),
    ];
    for reason in RunFailure::ALL {
        if *reason == RunFailure::PerriStopped {
            continue;
        }
        let name = format!("failed_{}", reason.as_str());
        let stem = format!("f-{}", reason.as_str());
        out.push((
            name,
            state_frame(
                None,
                Some(run(&stem, RunState::Failed, Some(*reason), None)),
            ),
        ));
    }
    for detail in StopDetail::ALL {
        let name = format!("perri_stopped_{}", detail.as_str());
        let stem = format!("ps-{}", detail.as_str());
        out.push((
            name,
            state_frame(
                None,
                Some(run(
                    &stem,
                    RunState::Failed,
                    Some(RunFailure::PerriStopped),
                    Some(*detail),
                )),
            ),
        ));
    }
    let mut device = run("device", RunState::Running, None, None);
    device.started_by = StartedBy {
        kind: StarterKind::Device,
        name: "Sample iPhone".into(),
    };
    out.push((
        "started_by_a_device".into(),
        state_frame(None, Some(device)),
    ));
    out
}

fn as_object(frames: &[(String, ServerMsg)]) -> Value {
    let mut map = serde_json::Map::new();
    for (name, frame) in frames {
        map.insert(name.clone(), serde_json::to_value(frame).unwrap());
    }
    Value::Object(map)
}

fn round_trips_server(v: &Value) {
    let back: ServerMsg = serde_json::from_value(v.clone()).expect("decodes");
    assert_eq!(&serde_json::to_value(&back).unwrap(), v);
}

fn round_trips_client(v: &Value) {
    let back: ClientMsg = serde_json::from_value(v.clone()).expect("decodes");
    assert_eq!(&serde_json::to_value(&back).unwrap(), v);
}

#[test]
fn every_run_word_round_trips() {
    fn words<T>(all: &[T], word: impl Fn(T) -> &'static str) -> Vec<(Value, T)>
    where
        T: Copy,
    {
        all.iter()
            .map(|v| (Value::String(word(*v).to_string()), *v))
            .collect()
    }
    for (w, v) in words(RunState::ALL, RunState::as_str) {
        assert_eq!(serde_json::to_value(v).unwrap(), w);
        assert_eq!(serde_json::from_value::<RunState>(w).unwrap(), v);
    }
    for (w, v) in words(RunFailure::ALL, RunFailure::as_str) {
        assert_eq!(serde_json::to_value(v).unwrap(), w);
        assert_eq!(serde_json::from_value::<RunFailure>(w).unwrap(), v);
    }
    for (w, v) in words(StopDetail::ALL, StopDetail::as_str) {
        assert_eq!(serde_json::to_value(v).unwrap(), w);
        assert_eq!(serde_json::from_value::<StopDetail>(w).unwrap(), v);
    }
    // The words themselves, written out.
    let states: Vec<&str> = RunState::ALL.iter().map(|s| s.as_str()).collect();
    assert_eq!(states, ["queued", "running", "done", "failed"]);
    let mut failures: Vec<&str> = RunFailure::ALL.iter().map(|s| s.as_str()).collect();
    failures.sort();
    assert_eq!(
        failures,
        [
            "claude_unavailable",
            "github_unreachable",
            "perri_disabled",
            "perri_stopped"
        ]
    );
    let mut details: Vec<&str> = StopDetail::ALL.iter().map(|s| s.as_str()).collect();
    details.sort();
    assert_eq!(
        details,
        [
            "daemon_restarted",
            "session_died",
            "spend_cap",
            "stopped_on_mac",
            "timed_out"
        ]
    );
}

#[test]
fn the_run_state_frame_is_committed() {
    let frames = state_frames();
    let runs: Vec<&PerriRunWire> = frames
        .iter()
        .filter_map(|(_, f)| match f {
            ServerMsg::PerriRunState { run: Some(r), .. } => Some(r),
            _ => None,
        })
        .collect();
    for s in RunState::ALL {
        assert!(runs.iter().any(|r| r.state == *s), "no run is {s:?}");
    }
    for f in RunFailure::ALL {
        assert!(
            runs.iter().any(|r| r.failure == Some(*f)),
            "no run failed {f:?}"
        );
    }
    for d in StopDetail::ALL {
        assert!(
            runs.iter()
                .any(|r| r.stop_detail == Some(*d) && r.failure == Some(RunFailure::PerriStopped)),
            "no run stopped {d:?}"
        );
    }
    let frames = as_object(&frames);
    check("server-perri-run-state.json", &frames);

    // The contract, written out here.
    let idle = &frames["idle"];
    assert_eq!(idle["type"], "perri_run_state");
    assert_eq!(idle["request_id"], "req-1");
    assert_eq!(idle.get("run"), Some(&Value::Null), "no run is run: null");
    assert!(
        frames["running"].get("request_id").is_none(),
        "absent, not null, when pushed"
    );
    assert_eq!(
        frames["running"]["run"],
        json!({
            "run_id": fid("running"),
            "state": "running",
            "started_by": {"kind": "mac", "name": "sample-mac"},
            "started_at_ms": ms(9),
            "updated_at_ms": ms(10),
            "total": 12,
            "reviewed": 7,
            "decided": 5,
            "left_for_host": 2,
            "waiting": 4,
        })
    );
    assert_eq!(frames["queued"]["run"]["state"], "queued");
    let done = &frames["done"]["run"];
    assert_eq!(done["state"], "done");
    assert_eq!(done["ended_at_ms"], ms(10));
    assert!(done.get("failure").is_none() && done.get("stop_detail").is_none());
    let gh = &frames["failed_github_unreachable"]["run"];
    assert_eq!(gh["state"], "failed");
    assert_eq!(gh["failure"], "github_unreachable");
    assert!(gh.get("stop_detail").is_none(), "{gh}");
    assert_eq!(
        frames["failed_claude_unavailable"]["run"]["failure"],
        "claude_unavailable"
    );
    assert_eq!(
        frames["failed_perri_disabled"]["run"]["failure"],
        "perri_disabled"
    );
    for detail in [
        "session_died",
        "daemon_restarted",
        "timed_out",
        "spend_cap",
        "stopped_on_mac",
    ] {
        let r = &frames[format!("perri_stopped_{detail}").as_str()]["run"];
        assert_eq!(r["failure"], "perri_stopped", "{detail}");
        assert_eq!(r["stop_detail"], detail, "{detail}");
    }
    assert_eq!(
        frames["started_by_a_device"]["run"]["started_by"],
        json!({"kind": "device", "name": "Sample iPhone"})
    );

    for frame in frames.as_object().unwrap().values() {
        round_trips_server(frame);
    }
}

#[test]
fn every_start_result_is_committed() {
    let result = |r: StartResult| ServerMsg::PerriRunStartResult {
        request_id: "req-5".into(),
        result: r,
    };
    let mut frames = vec![
        (
            "started".to_string(),
            result(StartResult::Started {
                run_id: fid("run-1"),
            }),
        ),
        (
            "already_running".into(),
            result(StartResult::AlreadyRunning {
                run_id: fid("run-1"),
            }),
        ),
    ];
    for reason in RunFailure::ALL {
        frames.push((
            format!("failed_{}", reason.as_str()),
            result(StartResult::Failed { reason: *reason }),
        ));
    }
    frames.push((
        "not_operator_app".into(),
        result(StartResult::NotOperatorApp),
    ));
    frames.push(("save_failed".into(), result(StartResult::SaveFailed)));
    let frames = as_object(&frames);
    check("server-perri-run-start-result.json", &frames);

    let started = &frames["started"];
    assert_eq!(started["type"], "perri_run_start_result");
    assert_eq!(started["request_id"], "req-5");
    assert_eq!(
        started["result"],
        json!({"code": "started", "run_id": fid("run-1")})
    );
    assert_eq!(
        frames["already_running"]["result"],
        json!({"code": "already_running", "run_id": fid("run-1")})
    );
    for reason in [
        "github_unreachable",
        "claude_unavailable",
        "perri_stopped",
        "perri_disabled",
    ] {
        assert_eq!(
            frames[format!("failed_{reason}").as_str()]["result"],
            json!({"code": "failed", "reason": reason}),
            "{reason}"
        );
    }
    for code in ["not_operator_app", "save_failed"] {
        assert_eq!(frames[code]["result"], json!({"code": code}), "{code}");
    }
    for frame in frames.as_object().unwrap().values() {
        round_trips_server(frame);
    }
}

#[test]
fn the_verbs_are_committed() {
    let frames = json!({
        "start": ClientMsg::PerriRunStart {
            request_id: "req-1".into(),
            operator_nonce: Some("nonce-1".into()),
        },
        "start_without_nonce": ClientMsg::PerriRunStart {
            request_id: "req-2".into(),
            operator_nonce: None,
        },
        "stop": ClientMsg::PerriRunStop { request_id: "req-3".into() },
        "get": ClientMsg::PerriRunGet { request_id: "req-4".into() },
    });
    check("client-perri-run-start.json", &frames);

    assert_eq!(
        frames["start"],
        json!({"type": "perri_run_start", "request_id": "req-1", "operator_nonce": "nonce-1"})
    );
    assert_eq!(
        frames["start_without_nonce"],
        json!({"type": "perri_run_start", "request_id": "req-2"})
    );
    assert_eq!(
        frames["stop"],
        json!({"type": "perri_run_stop", "request_id": "req-3"})
    );
    assert_eq!(
        frames["get"],
        json!({"type": "perri_run_get", "request_id": "req-4"})
    );
    for name in ["start", "start_without_nonce", "stop", "get"] {
        round_trips_client(&frames[name]);
    }
}

#[test]
fn a_newer_daemons_values_decode_as_unknown() {
    assert_eq!(
        serde_json::from_value::<RunState>(json!("paused")).unwrap(),
        RunState::Unknown
    );
    assert_eq!(
        serde_json::from_value::<RunFailure>(json!("cosmic_rays")).unwrap(),
        RunFailure::Unknown
    );
    assert_eq!(
        serde_json::from_value::<StopDetail>(json!("power_cut")).unwrap(),
        StopDetail::Unknown
    );
    assert_eq!(
        serde_json::from_value::<StartResult>(json!({"code": "from_the_future"})).unwrap(),
        StartResult::Unknown
    );

    // In a whole frame.
    let frame: ServerMsg = serde_json::from_value(json!({
        "type": "perri_run_state",
        "run": {
            "run_id": fid("future"),
            "state": "paused",
            "failure": "cosmic_rays",
            "stop_detail": "power_cut",
            "started_by": {"kind": "watch", "name": "Sample Watch"},
            "started_at_ms": ms(9),
            "updated_at_ms": ms(10),
            "total": 1, "reviewed": 0, "decided": 0, "left_for_host": 0, "waiting": 0
        }
    }))
    .expect("a newer daemon's frame decodes");
    match frame {
        ServerMsg::PerriRunState {
            request_id: None,
            run: Some(r),
        } => {
            assert_eq!(r.state, RunState::Unknown);
            assert_eq!(r.failure, Some(RunFailure::Unknown));
            assert_eq!(r.stop_detail, Some(StopDetail::Unknown));
            assert_eq!(r.started_by.kind, StarterKind::Unknown);
        }
        other => panic!("{other:?}"),
    }
    let frame: ServerMsg = serde_json::from_value(json!({
        "type": "perri_run_start_result", "request_id": "r",
        "result": {"code": "from_the_future", "extra": 1}
    }))
    .expect("a newer daemon's result decodes");
    assert!(matches!(
        frame,
        ServerMsg::PerriRunStartResult {
            result: StartResult::Unknown,
            ..
        }
    ));
}

#[test]
fn the_feature_is_named_perri_run_v1() {
    assert_eq!(FEATURE_PERRI_RUN, "perri_run_v1");
}

#[test]
fn no_fixture_holds_a_credential() {
    if updating() {
        return;
    }
    for name in FILES {
        let text = std::fs::read_to_string(dir().join(name))
            .unwrap_or_else(|e| panic!("{name}: {e}; run with UPDATE_GOLDEN=1"));
        for shape in ["ghp_", "github_pat_", "AKIA", "sk-", "BEGIN ", "Bearer "] {
            assert!(!text.contains(shape), "{name} holds {shape}");
        }
        let _: Value = serde_json::from_str(&text).unwrap();
    }
}

// ═══ where the frames may go ══════════════════════════════════════════════════

fn server_frames() -> Vec<ServerMsg> {
    vec![
        state_frame(
            Some("req-1"),
            Some(run("running", RunState::Running, None, None)),
        ),
        state_frame(None, Some(run("running", RunState::Running, None, None))),
        state_frame(Some("req-2"), None),
        ServerMsg::PerriRunStartResult {
            request_id: "req-3".into(),
            result: StartResult::Started {
                run_id: fid("run-1"),
            },
        },
        ServerMsg::PerriRunStartResult {
            request_id: "req-4".into(),
            result: StartResult::NotOperatorApp,
        },
    ]
}

fn client_verbs() -> Vec<ClientMsg> {
    vec![
        ClientMsg::PerriRunStart {
            request_id: "r".into(),
            operator_nonce: Some("guess".into()),
        },
        ClientMsg::PerriRunStart {
            request_id: "r".into(),
            operator_nonce: None,
        },
        ClientMsg::PerriRunStop {
            request_id: "r".into(),
        },
        ClientMsg::PerriRunGet {
            request_id: "r".into(),
        },
    ]
}

fn network_trusts() -> Vec<PeerTrust> {
    vec![
        PeerTrust::Tcp,
        PeerTrust::Paired,
        PeerTrust::Routed,
        PeerTrust::Satellite {
            admin: SatelliteAdmin::Full,
        },
        PeerTrust::Satellite {
            admin: SatelliteAdmin::RevokeOnly,
        },
        PeerTrust::Satellite {
            admin: SatelliteAdmin::ReadOnly,
        },
        PeerTrust::Satellite {
            admin: SatelliteAdmin::Off,
        },
    ]
}

#[test]
fn both_server_frames_are_local_only_and_no_network_peer_may_receive_them() {
    let tags = SensitiveTags::default();
    for frame in server_frames() {
        assert_eq!(
            classify_server_msg(&frame),
            ServerClass::LocalOnly,
            "{frame:?}"
        );
        for trust in network_trusts() {
            assert!(trust.is_network(), "precondition: {trust:?}");
            assert!(
                !may_receive(trust, &frame, &tags),
                "{trust:?} may receive {frame:?}"
            );
            assert!(
                outbound(trust, frame.clone(), &tags).is_none(),
                "{trust:?} is sent {frame:?}"
            );
        }
        assert!(may_receive(PeerTrust::OperatorApp, &frame, &tags));
    }
}

#[test]
fn neither_server_frame_rides_a_satellites_uplink() {
    let tags = SensitiveTags::default();
    for frame in server_frames() {
        assert!(
            redact_for_uplink_metadata(frame.clone(), &[7u8; 32], &tags).is_none(),
            "{frame:?} would be uplinked"
        );
    }
}

#[test]
fn the_three_verbs_are_refused_for_every_network_peer() {
    let tags = SensitiveTags::default();
    for verb in client_verbs() {
        assert!(refused_for_network(&verb), "{verb:?}");
        assert!(refuse_for_network(&verb, &tags), "{verb:?}");
        assert!(!satellite_allowed(&verb), "a satellite may send {verb:?}");
    }
}

#[test]
fn the_push_engine_maps_neither_frame_and_handles_no_verb() {
    use nostromo::push::{Dispatched, PushEngine};
    let dir = tempfile::tempdir().unwrap();
    let cfg = nostromo::config::PushConfig {
        state_dir: Some(dir.path().join("push")),
        ..Default::default()
    };
    let engine = PushEngine::with_sender(
        Arc::new(move || cfg.clone()),
        "local".into(),
        None,
        Arc::new(nostromo::push::transport::RecordingTransport::new()),
        nostromo::push::SenderInfo::default(),
    )
    .expect("engine");
    for frame in server_frames() {
        assert!(
            !engine.ingest(frame.clone(), Utc::now()),
            "{frame:?} was ingested"
        );
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    for verb in client_verbs() {
        assert_eq!(
            engine.dispatch(&verb, PeerTrust::Paired, Some("d1"), &tx),
            Dispatched::NotHandled,
            "{verb:?}"
        );
    }
    assert!(
        rx.try_recv().is_err(),
        "the push engine answered a run verb"
    );
}

// ═══ the verbs over a real daemon socket ══════════════════════════════════════

struct Daemon {
    rig: Rig,
    /// The runner (fake session host and preflight) the daemon is wired with.
    world: World,
}

async fn daemon() -> Daemon {
    let rig = Rig::new().await;
    let world = World::new(Setup::default());
    {
        let mut mgr = rig.session_mgr.lock().unwrap();
        mgr.configure_perri_decisions(Arc::clone(&world.engine));
        mgr.configure_perri_run(Arc::clone(&world.runner));
    }
    Daemon { rig, world }
}

impl Daemon {
    async fn app(&self) -> Conn {
        let app = self.rig.unix(vec![], true).await;
        assert!(app.operator_nonce().is_some(), "precondition: the app");
        app
    }

    async fn plain(&self) -> Conn {
        let plain = self.rig.unix(vec![], false).await;
        assert!(
            plain.operator_nonce().is_none(),
            "precondition: not the app"
        );
        plain
    }

    async fn tcp(&self) -> Conn {
        let mut c = self.rig.tcp_raw().await;
        c.handshake(&[], vec![], true).await;
        c
    }

    async fn device(&self) -> Conn {
        let minted = self.rig.mint_device("Sample iPhone");
        self.rig.device(&minted.token, &[], vec![]).await
    }

    fn status(&self) -> Option<(RunState, Option<RunFailure>, Option<StopDetail>)> {
        self.world
            .runner
            .current()
            .map(|r| (r.state, r.failure, r.stop_detail))
    }
}

async fn start(conn: &mut Conn, nonce: Option<String>) -> StartResult {
    let rid = request_id();
    conn.send(&ClientMsg::PerriRunStart {
        request_id: rid.clone(),
        operator_nonce: nonce,
    })
    .await;
    let reply = conn
        .next_matching(
            "the start result",
            move |m| matches!(m, ServerMsg::PerriRunStartResult { request_id: r, .. } if *r == rid),
        )
        .await;
    match reply {
        ServerMsg::PerriRunStartResult { result, .. } => result,
        _ => unreachable!(),
    }
}

async fn get(conn: &mut Conn) -> Option<PerriRunWire> {
    let rid = request_id();
    conn.send(&ClientMsg::PerriRunGet {
        request_id: rid.clone(),
    })
    .await;
    let reply = conn
        .next_matching(
            "the run state",
            move |m| matches!(m, ServerMsg::PerriRunState { request_id: Some(r), .. } if *r == rid),
        )
        .await;
    match reply {
        ServerMsg::PerriRunState { run, .. } => run,
        _ => unreachable!(),
    }
}

fn is_run_frame(m: &ServerMsg) -> bool {
    matches!(
        m,
        ServerMsg::PerriRunState { .. } | ServerMsg::PerriRunStartResult { .. }
    )
}

fn is_refusal(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::Error { message } if message.contains("requires_secure_connection"))
}

#[tokio::test]
async fn the_welcome_names_perri_run_to_local_peers_when_the_runner_is_wired_and_never_to_a_network_peer(
) {
    let bare = Rig::new().await;
    let app = bare.unix(vec![], true).await;
    assert!(
        !app.features().iter().any(|f| f == FEATURE_PERRI_RUN),
        "named without a runner: {:?}",
        app.features()
    );
    drop(app);
    drop(bare);

    let d = daemon().await;
    let app = d.app().await;
    assert!(
        app.features().iter().any(|f| f == FEATURE_PERRI_RUN),
        "{:?}",
        app.features()
    );
    let tcp = d.tcp().await;
    assert!(
        !tcp.features().iter().any(|f| f == FEATURE_PERRI_RUN),
        "{:?}",
        tcp.features()
    );
    let device = d.device().await;
    assert!(
        !device.features().iter().any(|f| f == FEATURE_PERRI_RUN),
        "{:?}",
        device.features()
    );
}

#[tokio::test]
async fn a_start_is_taken_only_from_the_operator_app_with_its_own_nonce() {
    let d = daemon().await;
    let mut app = d.app().await;
    let nonce = app.operator_nonce().unwrap();
    let other_app = d.app().await;
    let others_nonce = other_app.operator_nonce().unwrap();
    assert_ne!(nonce, others_nonce, "precondition: a nonce per connection");

    // A plain local process, even holding the app's nonce.
    let mut plain = d.plain().await;
    assert_eq!(
        start(&mut plain, Some(nonce.clone())).await,
        StartResult::NotOperatorApp
    );
    // The app without a nonce, with a made-up one, with another connection's.
    for (what, n) in [
        ("no nonce", None),
        (
            "a made-up nonce",
            Some("a-nonce-that-is-not-its-own".to_string()),
        ),
        ("another connection's nonce", Some(others_nonce)),
    ] {
        assert_eq!(
            start(&mut app, n).await,
            StartResult::NotOperatorApp,
            "{what}"
        );
    }
    assert_eq!(d.status(), None, "nothing started");
    assert!(d.world.host.spawns().is_empty());

    // The app with its nonce.
    let run_id = match start(&mut app, Some(nonce.clone())).await {
        StartResult::Started { run_id } => run_id,
        other => panic!("{other:?}"),
    };
    assert_eq!(d.world.runner.current().unwrap().run_id, run_id);
    assert_eq!(d.status(), Some((RunState::Running, None, None)));
    let spawns = d.world.host.spawns();
    assert_eq!(spawns.len(), 1);
    assert_eq!(spawns[0].tag, PERRI_RUN_TAG);

    // A second start finds it.
    assert_eq!(
        start(&mut app, Some(nonce)).await,
        StartResult::AlreadyRunning { run_id }
    );
    assert_eq!(d.world.host.spawns().len(), 1);
}

#[tokio::test]
async fn a_failed_preflight_reaches_the_app_with_its_reason() {
    let d = daemon().await;
    d.world.preflight.enabled.store(false, Ordering::SeqCst);
    let mut app = d.app().await;
    let nonce = app.operator_nonce();
    assert_eq!(
        start(&mut app, nonce).await,
        StartResult::Failed {
            reason: RunFailure::PerriDisabled
        }
    );
    assert!(d.world.host.spawns().is_empty());
}

#[tokio::test]
async fn the_app_may_stop_a_run_without_its_nonce() {
    let d = daemon().await;
    let mut app = d.app().await;
    let nonce = app.operator_nonce();
    assert!(matches!(
        start(&mut app, nonce).await,
        StartResult::Started { .. }
    ));

    app.send(&ClientMsg::PerriRunStop {
        request_id: request_id(),
    })
    .await;
    eventually("the run to be stopped", || {
        d.status()
            == Some((
                RunState::Failed,
                Some(RunFailure::PerriStopped),
                Some(StopDetail::StoppedOnMac),
            ))
    })
    .await;
    assert!(d.world.host.stops().iter().any(|t| t == PERRI_RUN_TAG));
}

#[tokio::test]
async fn the_run_state_is_sent_to_the_app_and_to_nobody_else() {
    let d = daemon().await;
    let mut app = d.app().await;
    assert_eq!(get(&mut app).await, None, "idle");

    let run_id = match d.world.runner.start(by_mac()).await {
        nostromo::perri_run::StartOutcome::Started { run_id } => run_id,
        other => panic!("{other:?}"),
    };
    let run = get(&mut app).await.expect("the app sees the run");
    assert_eq!(run.run_id, run_id);
    assert_eq!(run.state, RunState::Running);
    assert_eq!(run.total, 3);

    let mut plain = d.plain().await;
    assert_eq!(
        get(&mut plain).await,
        None,
        "a plain local process sees no run"
    );
}

#[tokio::test]
async fn a_network_peer_sending_any_run_verb_is_refused_and_nothing_starts() {
    let d = daemon().await;
    let mut tcp = d.tcp().await;
    let mut device = d.device().await;
    for (who, conn) in [("tcp", &mut tcp), ("device", &mut device)] {
        for verb in client_verbs() {
            conn.send(&verb).await;
            conn.sync().await;
            let frames = conn.take_all();
            assert!(
                frames.iter().any(is_refusal),
                "{who}: {verb:?} was not refused: {frames:?}"
            );
            assert!(
                !frames.iter().any(is_run_frame),
                "{who}: {verb:?} was answered: {frames:?}"
            );
        }
    }
    assert_eq!(d.status(), None, "a network peer started a run");
    assert!(d.world.host.spawns().is_empty());
}
