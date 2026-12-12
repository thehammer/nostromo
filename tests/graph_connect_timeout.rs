//! The Graph client's connect timeout ends a TCP handshake that never
//! completes, long before the whole-request timeout.
//!
//! Linux only: a listener whose accept queue is full drops further SYNs, so a
//! client's connect just hangs, all on loopback (no real network). macOS
//! answers an overflowing queue differently (and not always the same way),
//! which would make this flaky there. The other deadline tests live in
//! `tests/fred_fetch_deadlines.rs`.
#![cfg(target_os = "linux")]

use std::time::{Duration, Instant};

use nostromo::data::graph_client::{failure_reason, GraphClient, GraphOptions};
use serde_json::Value;
use tempfile::TempDir;
use tokio::net::TcpStream;

fn has_reqwest_connect_failure(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<reqwest::Error>()
            .is_some_and(|r| r.is_timeout() || r.is_connect())
    })
}

#[tokio::test]
async fn a_connection_that_never_completes_fails_at_the_connect_timeout_not_the_request_timeout() {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let listener = socket.listen(1).unwrap();
    let addr = listener.local_addr().unwrap();

    // Fill the accept queue with connections nobody accepts, until one more
    // connect hangs.
    let mut queued = Vec::new();
    let mut full = false;
    for _ in 0..16 {
        match tokio::time::timeout(Duration::from_millis(500), TcpStream::connect(addr)).await {
            Ok(Ok(s)) => queued.push(s),
            Ok(Err(e)) => panic!("harness: the connect was refused: {e}"),
            Err(_) => {
                full = true;
                break;
            }
        }
    }
    assert!(full, "harness: could not fill the accept queue");

    let dir = TempDir::new().unwrap();
    let base = format!("http://{addr}");
    let opts = GraphOptions {
        graph_base: base.clone(),
        login_base: base,
        use_m365_cli: false,
        connect_timeout: Duration::from_millis(200),
        request_timeout: Duration::from_secs(30),
        ..GraphOptions::default()
    };
    let graph = GraphClient::with_options(
        "test-client".into(),
        "common".into(),
        dir.path().join("graph-token.json"),
        opts,
    )
    .await
    .expect("graph client builds");

    let started = Instant::now();
    let err = tokio::time::timeout(Duration::from_secs(5), graph.get_json::<Value>("/me/ping"))
        .await
        .expect("the connect attempt was not cut short by the 200 ms connect timeout")
        .expect_err("a handshake that never completes is an error");
    assert!(
        started.elapsed() >= Duration::from_millis(190),
        "failed before the 200 ms connect timeout: {:?}",
        started.elapsed()
    );
    assert!(
        has_reqwest_connect_failure(&err),
        "not a connect timeout: {err:#}"
    );
    let reason = failure_reason("Mail fetch failed", &err);
    assert!(
        reason.contains("could not reach Microsoft Graph"),
        "{reason}"
    );
    assert!(!reason.contains("127.0.0.1"), "{reason}");
    drop(queued);
}
