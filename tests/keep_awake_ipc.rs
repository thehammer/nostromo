//! The keep-awake verbs and state frame over real sockets:
//!
//! * `keep_awake_set` is honoured only from the verified operator app: it
//!   writes `config.toml` first, then applies (off releases at once); a save
//!   failure applies nothing; another local process is refused
//!   (`not_operator_app`) and a TCP peer is refused;
//! * `keep_awake_get` answers the operator app with the state;
//! * the state frame has no topic, is local only (a TCP peer never gets it)
//!   and the uplink redaction drops it; `keep_awake_v1` is advertised.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nostromo::data::keep_awake::decide::{Lid, Power};
use nostromo::data::keep_awake::platform::{FakePower, PowerFacts};
use nostromo::data::keep_awake::wire::{KeepAwakeState, PowerKind, Reason, Status};
use nostromo::data::keep_awake::{spawn, Deps, KeepAwakeHandle};
use nostromo::ipc::codec::{read_frame, write_frame};
use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::peer::{
    classify_server_msg, network_policy, NetworkPolicy, SensitiveTags, ServerClass,
};
use nostromo::ipc::peer_verify::{testing::FakePeerVerifier, PeerVerifier, MAC_APP_CLIENT_KIND};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg, FEATURE_KEEP_AWAKE, PROTOCOL_VERSION};
use nostromo::ipc::server::Server;
use nostromo::ipc::uplink_redact::redact_for_uplink_metadata;
use nostromo::ipc::SessionManager;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpStream, UnixStream};

const DEADLINE: Duration = Duration::from_secs(30);

struct Env {
    server: Server,
    socket_path: PathBuf,
    tcp_port: u16,
    fake: FakePower,
    handle: KeepAwakeHandle,
    config_path: PathBuf,
    _tmp: TempDir,
}

/// `config_path_is_a_directory` makes the config write fail.
async fn env(verifier: FakePeerVerifier, config_path_is_a_directory: bool) -> Env {
    let verifier: Arc<dyn PeerVerifier> = Arc::new(verifier);
    let tmp = TempDir::new().unwrap();
    let socket_path = tmp.path().join("test.sock");
    let session_mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
        tmp.path().join("sessions.json"),
    )));
    let decisions = Arc::new(Mutex::new(DecisionRegistry::new()));
    let server = Server::bind(
        &socket_path,
        Arc::clone(&session_mgr),
        tmp.path().join("perri-state"),
        Arc::clone(&decisions),
        verifier,
        false,
        nostromo::terminal::TerminalManager::in_memory(),
    )
    .unwrap();
    let tcp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tcp_port = tcp_listener.local_addr().unwrap().port();
    server.bind_tcp(
        tcp_listener,
        Arc::clone(&session_mgr),
        tmp.path().join("perri-state"),
        Arc::clone(&decisions),
    );

    let config_path = tmp.path().join("config.toml");
    if config_path_is_a_directory {
        std::fs::create_dir(&config_path).unwrap();
    }
    let fake = FakePower::new(PowerFacts {
        lid: Lid::Open,
        external_displays: Some(0),
        power: Power::Mains,
        battery_percent: None,
    });
    let handle = spawn(Deps {
        platform: Box::new(fake.clone()),
        enabled: true,
        config_path: config_path.clone(),
        paired: Box::new(|| true),
        broadcast_tx: server.tx.clone(),
        epoch_rx: None,
        timing: Default::default(),
    });
    // The first evaluation runs on the platform thread, after `spawn` returns.
    for _ in 0..200 {
        if handle.state().reason != Reason::FactsUnavailable {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    session_mgr
        .lock()
        .unwrap()
        .configure_keep_awake(handle.clone());
    Env {
        server,
        socket_path,
        tcp_port,
        fake,
        handle,
        config_path,
        _tmp: tmp,
    }
}

async fn send<S: AsyncWrite + Unpin>(s: &mut S, msg: &ClientMsg) {
    write_frame(s, &serde_json::to_vec(msg).unwrap())
        .await
        .unwrap();
}

async fn recv<S: AsyncRead + Unpin>(s: &mut S) -> Value {
    let bytes = tokio::time::timeout(DEADLINE, read_frame(s))
        .await
        .expect("timed out waiting for a frame")
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn recv_until<S: AsyncRead + Unpin>(s: &mut S, done: impl Fn(&Value) -> bool) -> Vec<Value> {
    let mut frames = vec![];
    loop {
        let v = recv(s).await;
        let stop = done(&v);
        frames.push(v);
        if stop {
            return frames;
        }
    }
}

/// Ping and read to the Pong; returns what arrived before it.
async fn sync<S: AsyncRead + AsyncWrite + Unpin>(s: &mut S) -> Vec<Value> {
    send(s, &ClientMsg::Ping).await;
    let mut frames = recv_until(s, |v| v["type"] == "pong").await;
    frames.pop();
    frames
}

/// Hello, Welcome, subscribe, synced. Returns the Welcome.
async fn handshake<S: AsyncRead + AsyncWrite + Unpin>(s: &mut S) -> Value {
    send(
        s,
        &ClientMsg::Hello {
            capabilities: Vec::new(),
            client_id: "keep-awake-it".into(),
            protocol_version: PROTOCOL_VERSION,
            client_kind: Some(MAC_APP_CLIENT_KIND.into()),
            client_build: None,
            role: None,
        },
    )
    .await;
    let welcome = recv(s).await;
    assert_eq!(welcome["type"], "welcome", "{welcome}");
    write_frame(
        s,
        &serde_json::to_vec(
            &json!({"type": "subscribe", "topics": [], "renders_decisions": false}),
        )
        .unwrap(),
    )
    .await
    .unwrap();
    sync(s).await;
    welcome
}

async fn unix(env: &Env) -> (UnixStream, Value) {
    let mut s = UnixStream::connect(&env.socket_path).await.unwrap();
    let welcome = handshake(&mut s).await;
    (s, welcome)
}

async fn tcp(env: &Env) -> (TcpStream, Value) {
    let mut s = TcpStream::connect(("127.0.0.1", env.tcp_port))
        .await
        .unwrap();
    let welcome = handshake(&mut s).await;
    (s, welcome)
}

fn errors(frames: &[Value]) -> Vec<String> {
    frames
        .iter()
        .filter(|f| f["type"] == "error")
        .filter_map(|f| f["message"].as_str().map(str::to_owned))
        .collect()
}

fn states(frames: &[Value]) -> Vec<&Value> {
    frames
        .iter()
        .filter(|f| f["type"] == "keep_awake_state")
        .collect()
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(50)).await;
}

// ── wire ──────────────────────────────────────────────────────────────────────

#[test]
fn the_state_frame_matches_its_golden_and_round_trips() {
    let msg = ServerMsg::KeepAwakeState {
        state: KeepAwakeState {
            enabled: true,
            status: Status::Holding,
            reason: Reason::Holding,
            power: PowerKind::Battery,
            battery_percent: Some(72),
        },
    };
    let golden: Value = serde_json::from_str(
        &std::fs::read_to_string("tests/fixtures/keep_awake/frame-keep-awake-state.json").unwrap(),
    )
    .unwrap();
    assert_eq!(serde_json::to_value(&msg).unwrap(), golden);
    let back: ServerMsg = serde_json::from_value(golden).unwrap();
    assert!(matches!(back, ServerMsg::KeepAwakeState { .. }));
}

#[test]
fn every_reason_has_its_snake_case_wire_name_and_round_trips() {
    // The match is exhaustive on purpose: a new reason must be given a wire
    // name here before this compiles.
    fn wire_name(r: Reason) -> &'static str {
        match r {
            Reason::Holding => "holding",
            Reason::SwitchedOff => "switched_off",
            Reason::Unsupported => "unsupported",
            Reason::NoDevicePaired => "no_device_paired",
            Reason::LidClosed => "lid_closed",
            Reason::BatteryLow => "battery_low",
            Reason::FactsUnavailable => "facts_unavailable",
            Reason::AssertionFailed => "assertion_failed",
            Reason::LidUnknown => "lid_unknown",
            Reason::Stopped => "stopped",
        }
    }
    let all = [
        Reason::Holding,
        Reason::SwitchedOff,
        Reason::Unsupported,
        Reason::NoDevicePaired,
        Reason::LidClosed,
        Reason::BatteryLow,
        Reason::FactsUnavailable,
        Reason::AssertionFailed,
        Reason::LidUnknown,
        Reason::Stopped,
    ];
    for reason in all {
        let v = serde_json::to_value(reason).unwrap();
        assert_eq!(v, json!(wire_name(reason)));
        let back: Reason = serde_json::from_value(v).unwrap();
        assert_eq!(back, reason);
    }
    assert_eq!(
        serde_json::to_value(Reason::LidUnknown).unwrap(),
        json!("lid_unknown")
    );
    assert_eq!(
        serde_json::to_value(Reason::Stopped).unwrap(),
        json!("stopped")
    );

    let frame = KeepAwakeState {
        enabled: true,
        status: Status::NotHolding,
        reason: Reason::Stopped,
        power: PowerKind::Unknown,
        battery_percent: None,
    };
    let v = serde_json::to_value(&frame).unwrap();
    assert_eq!(v["reason"], json!("stopped"));
    assert_eq!(serde_json::from_value::<KeepAwakeState>(v).unwrap(), frame);
}

#[test]
fn battery_percent_is_left_out_when_there_is_none() {
    let msg = ServerMsg::KeepAwakeState {
        state: KeepAwakeState {
            enabled: false,
            status: Status::NotHolding,
            reason: Reason::SwitchedOff,
            power: PowerKind::Mains,
            battery_percent: None,
        },
    };
    let v = serde_json::to_value(&msg).unwrap();
    assert!(v["state"].get("battery_percent").is_none(), "{v}");
}

#[test]
fn the_verbs_decode_from_their_wire_forms() {
    let get: ClientMsg = serde_json::from_value(json!({"type": "keep_awake_get"})).unwrap();
    assert!(matches!(get, ClientMsg::KeepAwakeGet {}));
    let set: ClientMsg =
        serde_json::from_value(json!({"type": "keep_awake_set", "enabled": false})).unwrap();
    assert!(matches!(set, ClientMsg::KeepAwakeSet { enabled: false }));
}

#[test]
fn the_state_frame_has_no_topic_is_local_only_and_is_dropped_by_uplink_redaction() {
    let msg = ServerMsg::KeepAwakeState {
        state: KeepAwakeState {
            enabled: true,
            status: Status::Holding,
            reason: Reason::Holding,
            power: PowerKind::Mains,
            battery_percent: None,
        },
    };
    assert!(msg.topic().is_none());
    assert_eq!(classify_server_msg(&msg), ServerClass::LocalOnly);
    assert!(redact_for_uplink_metadata(msg, &[0u8; 32], &SensitiveTags::default()).is_none());
    assert_eq!(
        network_policy(&ClientMsg::KeepAwakeSet { enabled: false }),
        NetworkPolicy::Refused
    );
    assert_eq!(
        network_policy(&ClientMsg::KeepAwakeGet {}),
        NetworkPolicy::Refused
    );
}

// ── who may use the switch ────────────────────────────────────────────────────

#[tokio::test]
async fn the_operator_app_turns_it_off_the_file_is_written_and_the_assertion_released() {
    let env = env(FakePeerVerifier::always_app(), false).await;
    let (mut app, welcome) = unix(&env).await;
    assert!(
        welcome["features"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == FEATURE_KEEP_AWAKE),
        "advertised to a local peer: {welcome}"
    );

    send(&mut app, &ClientMsg::KeepAwakeSet { enabled: false }).await;
    let reply = sync(&mut app).await;
    assert!(errors(&reply).is_empty(), "{reply:?}");
    settle().await;

    let text = std::fs::read_to_string(&env.config_path).unwrap();
    assert!(
        text.contains("[keep_awake]") && text.contains("enabled = false"),
        "{text}"
    );
    assert_eq!(env.fake.releases(), 1);
    assert_eq!(env.handle.state().reason, Reason::SwitchedOff);

    // The reply carries the state: the frame arrived with the reply or arrives next.
    let mut seen: Vec<Value> = states(&reply).into_iter().cloned().collect();
    while !seen.iter().any(|s| s["state"]["enabled"] == false) {
        seen.push(recv(&mut app).await);
    }
}

#[tokio::test]
async fn a_failed_save_applies_nothing() {
    let env = env(FakePeerVerifier::always_app(), true).await;
    let (mut app, _) = unix(&env).await;

    send(&mut app, &ClientMsg::KeepAwakeSet { enabled: false }).await;
    let reply = sync(&mut app).await;
    settle().await;

    assert!(
        errors(&reply).iter().any(|m| m == "keep_awake_save_failed"),
        "{reply:?}"
    );
    assert_eq!(env.fake.releases(), 0, "not applied");
    let s = env.handle.state();
    assert!(s.enabled && s.status == Status::Holding);
    // The current state still goes back.
    assert!(
        states(&reply).iter().any(|s| s["state"]["enabled"] == true),
        "{reply:?}"
    );
}

#[tokio::test]
async fn another_local_process_is_refused_and_nothing_changes() {
    let env = env(FakePeerVerifier::always_script(), false).await;
    let (mut local, welcome) = unix(&env).await;
    assert!(welcome["features"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f == FEATURE_KEEP_AWAKE));

    send(&mut local, &ClientMsg::KeepAwakeSet { enabled: false }).await;
    let set_reply = sync(&mut local).await;
    send(&mut local, &ClientMsg::KeepAwakeGet {}).await;
    let get_reply = sync(&mut local).await;
    settle().await;

    for frames in [&set_reply, &get_reply] {
        assert!(
            errors(frames)
                .iter()
                .any(|m| m.starts_with("not_operator_app")),
            "{frames:?}"
        );
        assert!(states(frames).is_empty());
    }
    assert!(!env.config_path.exists());
    assert_eq!(env.fake.releases(), 0);
    assert!(env.handle.state().enabled);
}

#[tokio::test]
async fn a_tcp_peer_is_refused_and_nothing_changes() {
    let env = env(FakePeerVerifier::always_app(), false).await;
    let (mut peer, welcome) = tcp(&env).await;
    assert!(
        !welcome["features"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == FEATURE_KEEP_AWAKE),
        "not advertised to a network peer: {welcome}"
    );

    send(&mut peer, &ClientMsg::KeepAwakeSet { enabled: false }).await;
    let set_reply = sync(&mut peer).await;
    send(&mut peer, &ClientMsg::KeepAwakeGet {}).await;
    let get_reply = sync(&mut peer).await;
    settle().await;

    for frames in [&set_reply, &get_reply] {
        assert!(
            errors(frames)
                .iter()
                .any(|m| m.contains("requires_secure_connection")),
            "{frames:?}"
        );
        assert!(states(frames).is_empty());
    }
    assert!(!env.config_path.exists());
    assert_eq!(env.fake.releases(), 0);
}

#[tokio::test]
async fn keep_awake_get_answers_the_operator_app_with_the_state() {
    let env = env(FakePeerVerifier::always_app(), false).await;
    let (mut app, _) = unix(&env).await;
    send(&mut app, &ClientMsg::KeepAwakeGet {}).await;
    let reply = sync(&mut app).await;
    let s = states(&reply);
    assert_eq!(s.len(), 1, "{reply:?}");
    assert_eq!(s[0]["state"]["status"], "holding");
    assert_eq!(s[0]["state"]["reason"], "holding");
    assert_eq!(s[0]["state"]["power"], "mains");
}

#[tokio::test]
async fn a_tcp_peer_never_receives_the_state_frame_while_a_local_one_does() {
    let env = env(FakePeerVerifier::always_app(), false).await;
    let (mut app, _) = unix(&env).await;
    let (mut peer, _) = tcp(&env).await;

    // A real change (published by the service) ...
    env.fake.set_facts(PowerFacts {
        lid: Lid::Open,
        external_displays: Some(0),
        power: Power::Battery,
        battery_percent: Some(80),
    });
    send(&mut app, &ClientMsg::KeepAwakeSet { enabled: true }).await;
    sync(&mut app).await;
    // ... forced onto the wire, then a fence.
    env.server.broadcast(ServerMsg::KeepAwakeState {
        state: env.handle.state(),
    });
    env.server.broadcast(ServerMsg::Pong);

    let mut frames = recv_until(&mut peer, |v| v["type"] == "pong").await;
    frames.pop();
    assert!(
        states(&frames).is_empty(),
        "a network peer got the state: {frames:?}"
    );

    let mut got = false;
    loop {
        let v = recv(&mut app).await;
        got |= v["type"] == "keep_awake_state";
        if v["type"] == "pong" {
            break;
        }
    }
    assert!(got, "the local operator app hears it");
}
