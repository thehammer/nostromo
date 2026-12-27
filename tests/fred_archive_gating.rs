//! A raw TCP client cannot archive or undo mail (AC34, and the network part of
//! AC38), against a real server.
//!
//! Each attempt is answered `not_operator_app`, leaves exactly one `refused`
//! audit line naming the `tcp` origin, and never reaches the archive service.
//!
//! This is its own test binary, with a single test, because the audit path
//! comes from the environment and the archive service is process-wide.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use nostromo::ipc::fred_archive_verbs::{
    install_fred_archive_service, FredArchiveMessageId, FredArchiveOp, FredArchiveOutcome,
    FredArchiveReason, FredArchiveService,
};
use nostromo::ipc::peer_verify::{testing::FakePeerVerifier, MAC_APP_CLIENT_KIND};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg, PROTOCOL_VERSION};
use nostromo::ipc::{
    codec::{read_frame, write_frame},
    decisions::DecisionRegistry,
    server::Server,
    SessionManager,
};
use nostromo::model::activity::ACTIVITY_PATH_ENV;
use serde_json::{json, Value};
use tokio::net::TcpStream;

#[derive(Default)]
struct CountingArchive {
    calls: AtomicUsize,
}

impl CountingArchive {
    fn called(&self) -> FredArchiveOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        FredArchiveOutcome {
            ok: true,
            reason: None,
        }
    }
}

#[async_trait]
impl FredArchiveService for CountingArchive {
    async fn archive(&self, _message_id: &str, _committed_at_ms: i64) -> FredArchiveOutcome {
        self.called()
    }

    async fn undo(&self, _message_id: &str, _requested_at_ms: i64) -> FredArchiveOutcome {
        self.called()
    }
}

async fn send(stream: &mut TcpStream, frame: &impl serde::Serialize) {
    let bytes = serde_json::to_vec(frame).unwrap();
    write_frame(stream, &bytes).await.expect("write frame");
}

async fn recv(stream: &mut TcpStream) -> ServerMsg {
    let bytes = tokio::time::timeout(Duration::from_secs(5), read_frame(stream))
        .await
        .expect("timed out waiting for a server frame")
        .expect("read frame");
    serde_json::from_slice(&bytes).unwrap()
}

/// Ping and read until Pong; returns everything before the Pong.
async fn sync(stream: &mut TcpStream) -> Vec<ServerMsg> {
    send(stream, &ClientMsg::Ping).await;
    let mut frames = Vec::new();
    loop {
        match recv(stream).await {
            ServerMsg::Pong => return frames,
            other => frames.push(other),
        }
    }
}

/// Hello -> Welcome -> Subscribe -> Ping/Pong.
async fn handshake(stream: &mut TcpStream) {
    send(
        stream,
        &ClientMsg::Hello {
            capabilities: Vec::new(),
            client_id: "fred-archive-gating-it".into(),
            protocol_version: PROTOCOL_VERSION,
            // Claiming to be the app never lifts a network peer.
            client_kind: Some(MAC_APP_CLIENT_KIND.into()),
            client_build: None,
            role: None,
        },
    )
    .await;
    match recv(stream).await {
        ServerMsg::Welcome { .. } => {}
        other => panic!("expected Welcome, got {other:?}"),
    }
    send(
        stream,
        &ClientMsg::Subscribe {
            topics: Vec::new(),
            renders_decisions: false,
            renders_approvals: false,
            capabilities: vec![],
            operator_nonce: None,
            resume: Default::default(),
            seq_epoch: None,
        },
    )
    .await;
    sync(stream).await;
}

fn audit_lines(log: &Path) -> Vec<Value> {
    let text = match std::fs::read_to_string(log) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => panic!("read the audit log: {e}"),
    };
    text.lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("not a JSON line ({e}): {l}")))
        .collect()
}

/// Send `frame`; expect one `not_operator_app` answer for `request_id` and
/// `op`, one new audit line, and no call to the archive service.
async fn assert_refused(
    stream: &mut TcpStream,
    frame: &impl serde::Serialize,
    request_id: &str,
    op: FredArchiveOp,
    log: &Path,
    service: &CountingArchive,
) {
    let before = audit_lines(log);

    send(stream, frame).await;
    match recv(stream).await {
        ServerMsg::FredArchiveResult {
            request_id: got_id,
            op: got_op,
            ok,
            reason,
            ..
        } => {
            assert_eq!(got_id, request_id);
            assert_eq!(got_op, op, "{request_id}");
            assert!(!ok, "{request_id}: a TCP peer's request succeeded");
            assert_eq!(
                reason,
                Some(FredArchiveReason::NotOperatorApp),
                "{request_id}"
            );
        }
        other => panic!("{request_id}: expected FredArchiveResult, got {other:?}"),
    }

    // Fence: no second answer, and anything late has had a round trip to land.
    let extra = sync(stream).await;
    assert!(
        !extra
            .iter()
            .any(|m| matches!(m, ServerMsg::FredArchiveResult { .. })),
        "{request_id}: a second result frame: {extra:?}"
    );

    let after = audit_lines(log);
    assert_eq!(
        after.len(),
        before.len() + 1,
        "{request_id}: exactly one new audit line: {after:?}"
    );
    assert_eq!(after[..before.len()], before[..], "{request_id}");
    let line = &after[before.len()];
    assert_eq!(line["kind"], "fred_archive", "{request_id}: {line}");
    assert_eq!(line["action"], "refused", "{request_id}: {line}");
    assert_eq!(line["origin"], "tcp", "{request_id}: {line}");

    assert_eq!(
        service.calls.load(Ordering::SeqCst),
        0,
        "{request_id}: the archive service was called"
    );
}

#[test]
fn a_tcp_client_cannot_archive_or_undo_and_each_attempt_is_audited() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let log = tmp.path().join("activity.jsonl");
    // Set before the runtime (and so the server) starts. `HOME` keeps anything
    // the server touches out of the real `~/.nostromo`, `~/.mother` and
    // `~/.claude`.
    std::env::set_var("HOME", tmp.path().join("home"));
    std::env::set_var("NOSTROMO_TERI_DIR", tmp.path().join("teri"));
    std::env::set_var(ACTIVITY_PATH_ENV, &log);

    let service = Arc::new(CountingArchive::default());
    install_fred_archive_service(Some(service.clone()));

    tokio::runtime::Runtime::new()
        .expect("tokio runtime")
        .block_on(async {
            let session_mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
                tmp.path().join("sessions.json"),
            )));
            let decisions = Arc::new(Mutex::new(DecisionRegistry::new()));
            let server = Server::bind(
                &tmp.path().join("test.sock"),
                Arc::clone(&session_mgr),
                tmp.path().join("perri-state"),
                Arc::clone(&decisions),
                Arc::new(FakePeerVerifier::always_app()),
                false,
                nostromo::terminal::TerminalManager::in_memory(),
            )
            .expect("bind unix socket");
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind tcp listener");
            let port = listener.local_addr().expect("local addr").port();
            server.bind_tcp(
                listener,
                session_mgr,
                tmp.path().join("perri-state"),
                decisions,
            );

            let mut tcp = TcpStream::connect(("127.0.0.1", port))
                .await
                .expect("tcp connect");
            handshake(&mut tcp).await;

            assert_refused(
                &mut tcp,
                &ClientMsg::FredArchive {
                    request_id: "tcp-archive".into(),
                    message_id: FredArchiveMessageId::Valid("message-1".into()),
                    committed_at_ms: 1_700_000_000_000,
                    operator_nonce: None,
                },
                "tcp-archive",
                FredArchiveOp::Archive,
                &log,
                &service,
            )
            .await;

            assert_refused(
                &mut tcp,
                &ClientMsg::FredUndoArchive {
                    request_id: "tcp-undo".into(),
                    message_id: FredArchiveMessageId::Valid("message-1".into()),
                    requested_at_ms: 1_700_000_001_000,
                    operator_nonce: None,
                },
                "tcp-undo",
                FredArchiveOp::Undo,
                &log,
                &service,
            )
            .await;

            // Naming several messages at once is refused the same way.
            assert_refused(
                &mut tcp,
                &json!({
                    "type": "fred_archive",
                    "request_id": "tcp-bulk",
                    "message_id": ["message-1", "message-2"],
                    "committed_at_ms": 1_700_000_002_000_i64,
                }),
                "tcp-bulk",
                FredArchiveOp::Archive,
                &log,
                &service,
            )
            .await;
        });
}
