//! Socket-level coverage for the ambient activity feed's daemon protocol,
//! mirroring the raw-socket harness pattern in `tests/pane_source_liveness.rs`.

use std::time::Duration;

use nostromo::ipc::codec::{read_frame, write_frame};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg, Topic};
use nostromo::ipc::{Server, SessionManager};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio::net::UnixStream;

// ── helpers (mirrors tests/pane_source_liveness.rs) ──────────────────────────

async fn send(stream: &mut UnixStream, msg: &ClientMsg) {
    let bytes = serde_json::to_vec(msg).unwrap();
    write_frame(stream, &bytes).await.unwrap();
}

async fn recv(stream: &mut UnixStream) -> ServerMsg {
    loop {
        let bytes = tokio::time::timeout(Duration::from_secs(5), read_frame(stream))
            .await
            .expect("timed out waiting for a server frame")
            .expect("read frame");
        let msg: ServerMsg = serde_json::from_slice(&bytes).unwrap();
        // Every local subscriber is replayed the Claude sign-in picture (CL1)
        // and the terminal list on connect: frames this file's tests are not about.
        if !matches!(
            msg,
            ServerMsg::ClaudeLoginState { .. } | ServerMsg::TerminalList { .. }
        ) {
            return msg;
        }
    }
}

async fn handshake(stream: &mut UnixStream, topics: Vec<Topic>) {
    send(
        stream,
        &ClientMsg::Hello {
            capabilities: Vec::new(),
            client_id: "activity-it".into(),
            protocol_version: 4,
            client_kind: None,
            client_build: None,
            role: None,
        },
    )
    .await;
    assert!(matches!(recv(stream).await, ServerMsg::Welcome { .. }));
    send(
        stream,
        &ClientMsg::Subscribe {
            topics,
            renders_decisions: false,
            renders_approvals: false,
            capabilities: vec![],
            operator_nonce: None,
            resume: Default::default(),
            seq_epoch: None,
        },
    )
    .await;
}

// ── tests ─────────────────────────────────────────────────────────────────────

/// A client subscribed to `Topic::Activity` that sends
/// `ClientMsg::ActivitySnapshotRequest` must receive a
/// `ServerMsg::ActivitySnapshot` in response.
#[tokio::test]
async fn activity_snapshot_request_yields_an_activity_snapshot() {
    let tmp = TempDir::new().unwrap();
    let socket_path = tmp.path().join("nostromd.sock");

    let session_mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
        tmp.path().join("sessions.json"),
    )));
    let decisions = Arc::new(Mutex::new(
        nostromo::ipc::decisions::DecisionRegistry::default(),
    ));

    let server = Server::bind(
        &socket_path,
        Arc::clone(&session_mgr),
        tmp.path().join("perri-state"),
        Arc::clone(&decisions),
        Arc::new(nostromo::ipc::peer_verify::MacPeerVerifier::new(
            tmp.path().join("operator-app.pin"),
        )),
        false,
        nostromo::terminal::TerminalManager::in_memory(),
    )
    .unwrap();

    let mut stream = UnixStream::connect(&socket_path).await.unwrap();
    handshake(&mut stream, vec![Topic::Activity]).await;

    // The handshake's own attach-replay sends one ActivitySnapshot per known
    // focus (none here) followed by one ActivityHealth — drain those first so
    // the explicit request's reply isn't confused with the replay.
    let health = recv(&mut stream).await;
    assert!(
        matches!(health, ServerMsg::ActivityHealth { .. }),
        "{health:?}"
    );

    send(
        &mut stream,
        &ClientMsg::ActivitySnapshotRequest {
            tag: "cody-1".into(),
            host: None,
        },
    )
    .await;

    let msg = recv(&mut stream).await;
    match msg {
        ServerMsg::ActivitySnapshot { tag, .. } => assert_eq!(tag, "cody-1"),
        other => panic!("expected ActivitySnapshot, got {other:?}"),
    }

    drop(server);
}
