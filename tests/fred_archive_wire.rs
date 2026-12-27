//! Who may archive mail over the daemon's sockets, and what a refusal leaves in
//! the activity log.
//!
//! No archive service is installed, so nothing here can touch mail. The
//! activity log and `HOME` point at a temp dir before any thread of this test
//! process could read them.

use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use nostromo::ipc::codec::{read_frame, write_frame};
use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::fred_archive_verbs::FredArchiveMessageId;
use nostromo::ipc::peer_verify::{testing::FakePeerVerifier, MAC_APP_CLIENT_KIND};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg, PROTOCOL_VERSION};
use nostromo::ipc::server::Server;
use nostromo::ipc::SessionManager;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpStream, UnixStream};

/// The activity log for this whole test process.
fn activity_log() -> &'static PathBuf {
    static LOG: OnceLock<(TempDir, PathBuf)> = OnceLock::new();
    &LOG.get_or_init(|| {
        let dir = TempDir::new().expect("tempdir");
        let log = dir.path().join("activity.jsonl");
        std::env::set_var("HOME", dir.path());
        std::env::set_var("NOSTROMO_ACTIVITY_PATH", &log);
        (dir, log)
    })
    .1
}

/// Run one test with the log to itself and empty.
fn isolated(test: impl Future<Output = ()>) {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let log = activity_log();
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let _ = std::fs::remove_file(log);
    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(test);
}

fn audit_lines() -> Vec<Value> {
    std::fs::read_to_string(activity_log())
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).expect("a JSON line"))
        .filter(|l| l["kind"] == "fred_archive")
        .collect()
}

struct Daemon {
    server: Server,
    socket: PathBuf,
    tmp: TempDir,
}

fn daemon(verifier: FakePeerVerifier) -> Daemon {
    let tmp = TempDir::new().expect("tempdir");
    let socket = tmp.path().join("t.sock");
    let sessions = Arc::new(Mutex::new(SessionManager::with_store_path(
        tmp.path().join("sessions.json"),
    )));
    let server = Server::bind(
        &socket,
        sessions,
        tmp.path().join("perri-state"),
        Arc::new(Mutex::new(DecisionRegistry::new())),
        Arc::new(verifier),
        false,
        nostromo::terminal::TerminalManager::in_memory(),
    )
    .expect("bind unix socket");
    Daemon {
        server,
        socket,
        tmp,
    }
}

async fn send<S: AsyncWrite + Unpin>(stream: &mut S, msg: &ClientMsg) {
    write_frame(stream, &serde_json::to_vec(msg).unwrap())
        .await
        .expect("write frame");
}

async fn recv<S: AsyncRead + Unpin>(stream: &mut S) -> ServerMsg {
    let bytes = tokio::time::timeout(Duration::from_secs(5), read_frame(stream))
        .await
        .expect("timed out waiting for a server frame")
        .expect("read frame");
    serde_json::from_slice(&bytes).unwrap()
}

/// `Hello` claiming to be the Mac app, then `Subscribe`; returns the Welcome's `operator_nonce`.
async fn hello<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S) -> Option<String> {
    send(
        stream,
        &ClientMsg::Hello {
            capabilities: Vec::new(),
            client_id: "fred-archive-it".into(),
            protocol_version: PROTOCOL_VERSION,
            client_kind: Some(MAC_APP_CLIENT_KIND.into()),
            client_build: None,
            role: None,
        },
    )
    .await;
    let nonce = match recv(stream).await {
        ServerMsg::Welcome { operator_nonce, .. } => operator_nonce,
        other => panic!("expected Welcome, got {other:?}"),
    };
    // The daemon expects a Subscribe before anything else.
    send(
        stream,
        &ClientMsg::Subscribe {
            topics: Vec::new(),
            renders_decisions: false,
            renders_approvals: false,
            capabilities: Vec::new(),
            operator_nonce: None,
            resume: Default::default(),
            seq_epoch: None,
        },
    )
    .await;
    nonce
}

/// Send `msg`, then `Ping`; every `fred_archive_result` before the `Pong`.
async fn results<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S, msg: &ClientMsg) -> Vec<Value> {
    send(stream, msg).await;
    send(stream, &ClientMsg::Ping).await;
    let mut out = Vec::new();
    loop {
        match recv(stream).await {
            ServerMsg::Pong => return out,
            m @ ServerMsg::FredArchiveResult { .. } => out.push(serde_json::to_value(m).unwrap()),
            _ => {}
        }
    }
}

fn verbs(nonce: Option<&str>) -> [(ClientMsg, &'static str); 2] {
    let message_id = FredArchiveMessageId::Valid("AAMk-1".into());
    [
        (
            ClientMsg::FredArchive {
                request_id: "r1".into(),
                message_id: message_id.clone(),
                committed_at_ms: 1,
                operator_nonce: nonce.map(String::from),
            },
            "archive",
        ),
        (
            ClientMsg::FredUndoArchive {
                request_id: "r1".into(),
                message_id,
                requested_at_ms: 1,
                operator_nonce: nonce.map(String::from),
            },
            "undo",
        ),
    ]
}

/// One refusing reply and one audit line.
fn assert_one_refusal(replies: &[Value], op: &str, reason: &str, outcome: &str, origin: &str) {
    assert_eq!(
        replies,
        [json!({
            "type": "fred_archive_result",
            "request_id": "r1",
            "op": op,
            "ok": false,
            "reason": reason,
            "message_id": "AAMk-1",
        })]
    );
    assert_one_audit(outcome, origin);
}

fn assert_one_audit(outcome: &str, origin: &str) {
    let lines = audit_lines();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["action"], "refused", "{lines:?}");
    assert_eq!(lines[0]["outcome"], outcome, "{lines:?}");
    assert_eq!(lines[0]["origin"], origin, "{lines:?}");
}

#[test]
fn a_network_peer_is_sent_no_result_and_audited_once() {
    isolated(async {
        let d = daemon(FakePeerVerifier::always_app());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind tcp");
        let port = listener.local_addr().unwrap().port();
        d.server.bind_tcp(
            listener,
            Arc::new(Mutex::new(SessionManager::with_store_path(
                d.tmp.path().join("tcp-sessions.json"),
            ))),
            d.tmp.path().join("perri-state"),
            Arc::new(Mutex::new(DecisionRegistry::new())),
        );
        let mut tcp = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("tcp connect");
        hello(&mut tcp).await;

        // `fred_archive_result` is withheld from network peers (see
        // `peer::classify_server_msg`), the refusal included.
        for (msg, _) in verbs(None) {
            let _ = std::fs::remove_file(activity_log());
            let replies = results(&mut tcp, &msg).await;
            assert!(replies.is_empty(), "{replies:?}");
            assert_one_audit("refused_network", "tcp");
        }
    });
}

#[test]
fn a_local_process_that_is_not_the_app_is_refused_and_audited_once() {
    isolated(async {
        let d = daemon(FakePeerVerifier::always_script());
        let mut s = UnixStream::connect(&d.socket).await.expect("connect");
        hello(&mut s).await;

        for (msg, op) in verbs(None) {
            let _ = std::fs::remove_file(activity_log());
            let replies = results(&mut s, &msg).await;
            assert_one_refusal(
                &replies,
                op,
                "not_operator_app",
                "not_operator_app",
                "local_other",
            );
        }
    });
}

#[test]
fn the_app_is_refused_without_its_connections_nonce() {
    isolated(async {
        let d = daemon(FakePeerVerifier::always_app());
        let mut s = UnixStream::connect(&d.socket).await.expect("connect");
        hello(&mut s).await;

        for nonce in [None, Some("wrong")] {
            for (msg, op) in verbs(nonce) {
                let _ = std::fs::remove_file(activity_log());
                let replies = results(&mut s, &msg).await;
                assert_one_refusal(&replies, op, "not_operator_app", "not_operator_app", "app");
            }
        }
    });
}

// Proves the daemon checks these two verbs' nonce at all: with it, the app gets
// past the gate (and is stopped only by there being no archive service).
#[test]
fn the_app_with_its_nonce_reaches_the_archive_handler() {
    isolated(async {
        let d = daemon(FakePeerVerifier::always_app());
        let mut s = UnixStream::connect(&d.socket).await.expect("connect");
        let nonce = hello(&mut s).await.expect("the app gets a nonce");

        for (msg, op) in verbs(Some(&nonce)) {
            let _ = std::fs::remove_file(activity_log());
            let replies = results(&mut s, &msg).await;
            assert_one_refusal(&replies, op, "needs_permission", "not_ready", "app");
        }
    });
}
