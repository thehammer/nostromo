//! The watch's HTTP path on the device listener's own port (`/v1/watch/pair`
//! and `/v1/watch/snapshot`), from outside: raw HTTP/1.1 over a loopback socket
//! against a real daemon front end (`tests/support/ws_rig.rs`).
//!
//! The rules table is `docs/device-watch.md`. What these pin: every refusal the
//! table names, with its status, in the order a caller can rely on; the
//! unauthenticated and authenticated rate limits; a client that stalls is cut at
//! the handshake timeout and never held open; every answer is JSON, `no-store`
//! and `Connection: close`; the token is never logged; and the phone's own
//! WebSocket upgrade, and what a non-upgrade `GET /` was answered before, are
//! untouched. What a snapshot carries is `tests/watch_snapshot.rs`; pairing is
//! `tests/watch_pairing.rs`.

use std::time::Duration;

use nostromo::ipc::devices::{DeviceKind, Egress, RevokedBy};
use nostromo::ipc::protocol::ServerMsg;
use nostromo::ipc::watch_http::{WATCH_ACT_VERBS, WATCH_ATTACH_FRAMES};
use nostromo::ipc::ws::WsLimits;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;
#[path = "support/watch_rig.rs"]
mod watch;
use watch::*;

const SNAPSHOT: &str = "/v1/watch/snapshot";
const PAIR: &str = "/v1/watch/pair";
const ATTACH: &str = "/v1/watch/attach";
const ACT: &str = "/v1/watch/act";

fn error_of(resp: &Http) -> String {
    resp.error()
}

// ── the rules table ───────────────────────────────────────────────────────────

#[tokio::test]
async fn any_origin_header_is_forbidden_on_every_watch_target() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    for path in [PAIR, SNAPSHOT, ATTACH, ACT, "/v1/watch/nothing"] {
        let req = request_with(
            "POST",
            path,
            &[
                "Host: 127.0.0.1",
                "Origin: http://evil.example",
                "Content-Type: application/json",
                "Content-Length: 2",
                &format!("Authorization: Bearer {}", watch.token),
            ],
            "{}",
        );
        let resp = exchange(rig.ws_port, &req).await;
        assert_eq!(resp.status, 403, "{path}: {}", resp.text());
        assert_eq!(error_of(&resp), "origin");
    }
    // Control: the same request without the Origin is served.
    assert_eq!(http_snapshot(rig.ws_port, &watch.token).await.status, 200);
}

#[tokio::test]
async fn a_body_that_is_not_json_is_unsupported_media_type_and_a_json_charset_is_fine() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    let auth = format!("Authorization: Bearer {}", watch.token);
    for content_type in [
        Some("Content-Type: text/plain"),
        Some("Content-Type: application/x-www-form-urlencoded"),
        Some("Content-Type: application/jsonx"),
        Some("Content-Type: "),
        None,
    ] {
        let mut lines = vec!["Host: x", "Content-Length: 2", auth.as_str()];
        if let Some(c) = content_type {
            lines.push(c);
        }
        for path in [PAIR, SNAPSHOT, ATTACH, ACT] {
            let resp = exchange(rig.ws_port, &request_with("POST", path, &lines, "{}")).await;
            assert_eq!(resp.status, 415, "{path} {content_type:?}: {}", resp.text());
            assert_eq!(error_of(&resp), "unsupported_media_type");
        }
    }
    for ok in [
        "application/json; charset=utf-8",
        "Application/JSON",
        "application/json ;charset=utf-8",
    ] {
        let req = request_with(
            "POST",
            SNAPSHOT,
            &[
                "Host: x",
                &format!("Content-Type: {ok}"),
                "Content-Length: 2",
                &auth,
            ],
            "{}",
        );
        let resp = exchange(rig.ws_port, &req).await;
        assert_eq!(resp.status, 200, "{ok}: {}", resp.text());
    }
}

#[tokio::test]
async fn a_request_with_no_content_length_is_length_required() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    for path in [PAIR, SNAPSHOT, ATTACH, ACT] {
        let req = request_with(
            "POST",
            path,
            &[
                "Host: x",
                "Content-Type: application/json",
                &format!("Authorization: Bearer {}", watch.token),
            ],
            "",
        );
        let resp = exchange(rig.ws_port, &req).await;
        assert_eq!(resp.status, 411, "{path}: {}", resp.text());
        assert_eq!(error_of(&resp), "length_required");
    }
}

#[tokio::test]
async fn a_chunked_body_or_any_transfer_encoding_is_a_bad_request_and_is_never_read() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    let auth = format!("Authorization: Bearer {}", watch.token);
    for lines in [
        vec![
            "Host: x",
            "Content-Type: application/json",
            "Transfer-Encoding: chunked",
            &auth,
        ],
        // With a length too: a smuggling shape, refused whole.
        vec![
            "Host: x",
            "Content-Type: application/json",
            "Content-Length: 2",
            "Transfer-Encoding: chunked",
            &auth,
        ],
        vec![
            "Host: x",
            "Content-Type: application/json",
            "Transfer-Encoding: identity",
            &auth,
        ],
    ] {
        for path in [PAIR, SNAPSHOT, ATTACH, ACT] {
            let resp = exchange(
                rig.ws_port,
                &request_with("POST", path, &lines, "2\r\n{}\r\n0\r\n\r\n"),
            )
            .await;
            assert_eq!(resp.status, 400, "{path} {lines:?}: {}", resp.text());
            assert_eq!(error_of(&resp), "transfer_encoding");
        }
    }
}

#[tokio::test]
async fn a_malformed_or_repeated_content_length_is_a_bad_request() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    let auth = format!("Authorization: Bearer {}", watch.token);
    let cases: Vec<Vec<&str>> = vec![
        vec!["Content-Length: abc"],
        vec!["Content-Length: -1"],
        vec!["Content-Length: +2"],
        vec!["Content-Length: 0x2"],
        vec!["Content-Length: 2 2"],
        vec!["Content-Length: 2", "Content-Length: 2"],
        vec!["Content-Length: 2", "Content-Length: 3"],
        vec!["Content-Length: 99999999999999999999"],
    ];
    for extra in cases {
        let mut lines = vec!["Host: x", "Content-Type: application/json", auth.as_str()];
        lines.extend(extra.iter().copied());
        let resp = exchange(rig.ws_port, &request_with("POST", SNAPSHOT, &lines, "{}")).await;
        assert_eq!(resp.status, 400, "{extra:?}: {}", resp.text());
        assert_eq!(error_of(&resp), "malformed");
    }
}

#[tokio::test]
async fn a_body_over_64_kib_is_payload_too_large_and_exactly_64_kib_is_taken() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    let head = |len: usize| {
        request_with(
            "POST",
            SNAPSHOT,
            &[
                "Host: x",
                "Content-Type: application/json",
                &format!("Content-Length: {len}"),
                &format!("Authorization: Bearer {}", watch.token),
            ],
            "",
        )
    };
    // Refused on the declared length, before any of the body is read: send the head only.
    for len in [65 * 1024 + 1, 1_000_000] {
        let resp = exchange(rig.ws_port, &head(len)).await;
        assert_eq!(resp.status, 413, "{len}: {}", resp.text());
        assert_eq!(error_of(&resp), "body_too_large");
    }
    // The pair path says the same.
    let resp = exchange(
        rig.ws_port,
        &request_with(
            "POST",
            PAIR,
            &[
                "Host: x",
                "Content-Type: application/json",
                "Content-Length: 70000",
            ],
            "",
        ),
    )
    .await;
    assert_eq!(resp.status, 413, "{}", resp.text());

    // Exactly 64 KiB of (JSON) body is within the limit.
    let mut body = String::from("{}");
    body.push_str(&" ".repeat(64 * 1024 - body.len()));
    assert_eq!(body.len(), 64 * 1024);
    let resp = exchange(rig.ws_port, &post(SNAPSHOT, Some(&watch.token), &body)).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
}

/// A request whose head (request line to the blank line) is exactly `size` bytes.
fn head_of_size(size: usize, token: &str) -> Vec<u8> {
    let base = format!(
        "POST {SNAPSHOT} HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: 2\r\nAuthorization: Bearer {token}\r\nX-Pad: "
    );
    let tail = "\r\n\r\n";
    assert!(size > base.len() + tail.len());
    let pad = "a".repeat(size - base.len() - tail.len());
    let mut out = format!("{base}{pad}{tail}").into_bytes();
    assert_eq!(out.len(), size);
    out.extend_from_slice(b"{}");
    out
}

#[tokio::test]
async fn a_header_block_over_8_kib_is_refused_and_one_of_exactly_8_kib_is_taken() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    let resp = exchange(rig.ws_port, &head_of_size(8 * 1024 + 1, &watch.token)).await;
    assert_eq!(resp.status, 431, "{}", resp.text());
    assert_eq!(error_of(&resp), "head_too_large");
    let resp = exchange(rig.ws_port, &head_of_size(20_000, &watch.token)).await;
    assert_eq!(resp.status, 431, "{}", resp.text());
    let resp = exchange(rig.ws_port, &head_of_size(8 * 1024, &watch.token)).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
}

#[tokio::test]
async fn an_unknown_target_is_not_found_and_a_query_string_is_not_a_credential() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    for path in [
        "/v1/watch/other",
        "/v1/watch/",
        "/v1/watch/snapshot/",
        "/v1/watch/pair/extra",
        "/v1/watch/Snapshot",
        "/v1/watch/snapshot?x=1",
        &format!("/v1/watch/snapshot?token={}", watch.token),
        &format!("/v1/watch/snapshot?access_token={}", watch.token),
    ] {
        let resp = exchange(rig.ws_port, &post(path, Some(&watch.token), "{}")).await;
        assert_eq!(resp.status, 404, "{path}: {}", resp.text());
        assert_eq!(error_of(&resp), "not_found");
        let no_header = exchange(rig.ws_port, &post(path, None, "{}")).await;
        assert_eq!(no_header.status, 404, "{path} without a header");
    }
}

#[tokio::test]
async fn every_method_but_post_is_method_not_allowed_with_an_allow_header_for_a_known_target() {
    let rig = Rig::new().await;
    for method in ["GET", "PUT", "DELETE", "PATCH", "OPTIONS"] {
        for path in [PAIR, SNAPSHOT, ATTACH, ACT] {
            let req = request_with(method, path, &["Host: x"], "");
            let resp = exchange(rig.ws_port, &req).await;
            assert_eq!(resp.status, 405, "{method} {path}: {}", resp.text());
            assert_eq!(resp.header("Allow"), Some("POST"), "{method} {path}");
            assert_eq!(error_of(&resp), "method_not_allowed");
        }
    }
    // An unknown target is not found whatever the method.
    let resp = exchange(
        rig.ws_port,
        &request_with("GET", "/v1/watch/other", &["Host: x"], ""),
    )
    .await;
    assert_eq!(resp.status, 404);
}

#[tokio::test]
async fn a_request_that_is_not_plain_http_1_is_a_bad_request() {
    let rig = Rig::new().await;
    let cases: Vec<Vec<u8>> = vec![
        // HTTP/2, a bare LF, a folded header line, a header with a space in its name.
        b"POST /v1/watch/snapshot HTTP/2\r\nHost: x\r\n\r\n".to_vec(),
        b"POST /v1/watch/snapshot HTTP/1.1\r\nHost: x\nContent-Length: 2\r\n\r\n{}".to_vec(),
        b"POST /v1/watch/snapshot HTTP/1.1\r\nHost: x\r\n folded\r\n\r\n".to_vec(),
        b"POST /v1/watch/snapshot HTTP/1.1\r\nBad Header: x\r\n\r\n".to_vec(),
        "POST /v1/watch/snapshot HTTP/1.1\r\nX-Note: caf\u{e9}\r\n\r\n"
            .as_bytes()
            .to_vec(),
    ];
    for req in cases {
        let resp = exchange(rig.ws_port, &req).await;
        assert!(
            resp.status == 400,
            "{:?} -> {}",
            String::from_utf8_lossy(&req),
            resp.text()
        );
    }
}

// ── authentication ────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_missing_unknown_or_malformed_token_is_unauthorized_unknown() {
    let rig = Rig::new().await;
    let cases: Vec<Vec<&str>> = vec![
        vec![],
        vec!["Authorization: Bearer not-a-token-this-server-ever-issued"],
        vec!["Authorization: Bearer "],
        vec!["Authorization: Basic Zm9vOmJhcg=="],
        vec!["Authorization: not-a-scheme"],
    ];
    for extra in cases {
        let mut lines = vec![
            "Host: x",
            "Content-Type: application/json",
            "Content-Length: 2",
        ];
        lines.extend(extra.iter().copied());
        let resp = exchange(rig.ws_port, &request_with("POST", SNAPSHOT, &lines, "{}")).await;
        assert_eq!(resp.status, 401, "{extra:?}: {}", resp.text());
        assert_eq!(resp.json(), json!({"error": "unknown"}), "{extra:?}");
    }
    // Two credentials are no credential.
    let watch = mint_watch(&rig, "Watch");
    let auth = format!("Authorization: Bearer {}", watch.token);
    let resp = exchange(
        rig.ws_port,
        &request_with(
            "POST",
            SNAPSHOT,
            &[
                "Host: x",
                "Content-Type: application/json",
                "Content-Length: 2",
                &auth,
                &auth,
            ],
            "{}",
        ),
    )
    .await;
    assert_eq!(resp.status, 400, "{}", resp.text());
}

#[tokio::test]
async fn a_revoked_watch_token_is_unauthorized_revoked_and_not_unknown() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    assert_eq!(http_snapshot(rig.ws_port, &watch.token).await.status, 200);
    rig.registry
        .revoke(&watch.device_id, RevokedBy::Operator)
        .unwrap();
    let resp = http_snapshot(rig.ws_port, &watch.token).await;
    assert_eq!(resp.status, 401, "{}", resp.text());
    assert_eq!(resp.json(), json!({"error": "revoked"}));
}

#[tokio::test]
async fn a_phone_ipad_or_satellite_token_is_forbidden_not_a_watch_and_gets_nothing() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    let ipad = rig
        .registry
        .redeem("iPad", DeviceKind::Ipad, None, None)
        .unwrap();
    let sat = rig
        .registry
        .redeem_with_egress(
            "kobe",
            DeviceKind::Satellite,
            None,
            Some(Egress::Personal),
            None,
        )
        .unwrap();
    for (what, token) in [
        ("phone", &phone.token),
        ("iPad", &ipad.token),
        ("satellite", &sat.token),
    ] {
        let resp = http_snapshot(rig.ws_port, token).await;
        assert_eq!(resp.status, 403, "{what}: {}", resp.text());
        assert_eq!(resp.json(), json!({"error": "not_a_watch"}), "{what}");
        assert!(resp.json().get("frames").is_none());
    }
    // A snapshot of a phone did not mark it seen.
    let (devices, _) = rig.registry.summaries(|_| false);
    assert!(devices.iter().all(|d| d.last_seen_at.is_none()));
}

#[tokio::test]
async fn a_body_that_is_not_a_json_object_is_a_bad_request_after_authentication() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    for body in ["not json", "[]", "\"x\"", "42", "null", "{"] {
        let resp = exchange(rig.ws_port, &post(SNAPSHOT, Some(&watch.token), body)).await;
        assert_eq!(resp.status, 400, "{body}: {}", resp.text());
        assert_eq!(error_of(&resp), "malformed");
    }
    // Pair: a code and a name are required, bounded strings.
    for body in [
        json!({}).to_string(),
        json!({"code": "123456"}).to_string(),
        json!({"name": "Watch"}).to_string(),
        json!({"code": 123456, "name": "Watch"}).to_string(),
        json!({"code": "1".repeat(65), "name": "Watch"}).to_string(),
        json!({"code": "123456", "name": "n".repeat(257)}).to_string(),
        "[]".to_string(),
        "nope".to_string(),
    ] {
        let resp = exchange(rig.ws_port, &post(PAIR, None, &body)).await;
        assert_eq!(resp.status, 400, "{body}: {}", resp.text());
        assert_eq!(error_of(&resp), "malformed", "{body}");
    }
}

// ── rate limits ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_thirty_first_authenticated_request_in_a_minute_is_too_many_with_a_retry_after() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Busy Watch");
    let other = mint_watch(&rig, "Quiet Watch");
    for n in 1..=30 {
        let resp = http_snapshot(rig.ws_port, &watch.token).await;
        assert_eq!(resp.status, 200, "request {n}: {}", resp.text());
    }
    let resp = http_snapshot(rig.ws_port, &watch.token).await;
    assert_eq!(resp.status, 429, "{}", resp.text());
    assert_eq!(error_of(&resp), "rate_limited");
    let retry: u64 = resp
        .header("Retry-After")
        .expect("a Retry-After")
        .parse()
        .expect("whole seconds");
    assert!((1..=60).contains(&retry), "{retry}");
    // The allowance is per watch.
    assert_eq!(http_snapshot(rig.ws_port, &other.token).await.status, 200);
}

#[tokio::test]
async fn twenty_requests_with_bad_tokens_from_one_address_then_too_many() {
    let rig = Rig::new().await;
    for n in 1..=20 {
        let resp = http_snapshot(rig.ws_port, "a-bearer-nobody-issued-4417").await;
        assert_eq!(resp.status, 401, "request {n}: {}", resp.text());
    }
    let resp = http_snapshot(rig.ws_port, "a-bearer-nobody-issued-4417").await;
    assert_eq!(resp.status, 429, "{}", resp.text());
    assert!(resp.header("Retry-After").is_some());
}

#[tokio::test]
async fn an_address_at_the_limit_is_told_the_same_for_a_right_token_and_a_wrong_one() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    for n in 1..=20 {
        let resp = http_snapshot(rig.ws_port, "a-bearer-nobody-issued-4417").await;
        assert_eq!(resp.status, 401, "guess {n}: {}", resp.text());
    }
    let right = http_snapshot(rig.ws_port, &watch.token).await;
    let wrong = http_snapshot(rig.ws_port, "another-bearer-nobody-issued-5528").await;
    let none = exchange(
        rig.ws_port,
        &request_with(
            "POST",
            SNAPSHOT,
            &[
                "Host: x",
                "Content-Type: application/json",
                "Content-Length: 2",
            ],
            "{}",
        ),
    )
    .await;
    for (what, resp) in [("right", &right), ("wrong", &wrong), ("no", &none)] {
        assert_eq!(
            resp.status,
            429,
            "a {what} token at the limit must be told 429: {}",
            resp.text()
        );
        assert_eq!(error_of(resp), "rate_limited", "{what}");
        assert!(resp.header("Retry-After").is_some(), "{what}");
    }
    // Identical answers: nothing in the reply tells the right token from the wrong one.
    assert_eq!(right.body, wrong.body);
    assert_eq!(right.body, none.body);
    assert_eq!(right.header("Retry-After"), wrong.header("Retry-After"));
    // And the right one was not served a snapshot: no frames in what it got.
    assert!(!right.text().contains("frames"), "{}", right.text());
}

#[tokio::test]
async fn an_address_under_the_limit_is_still_told_200_for_a_right_token_and_401_for_a_wrong_one() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    // Nineteen guesses: one short of the limit.
    for n in 1..=19 {
        let resp = http_snapshot(rig.ws_port, "a-bearer-nobody-issued-4417").await;
        assert_eq!(resp.status, 401, "guess {n}");
    }
    assert_eq!(
        http_snapshot(rig.ws_port, &watch.token).await.status,
        200,
        "a right token under the limit is served"
    );
    // A right token is not a guess: it did not use up the allowance.
    assert_eq!(http_snapshot(rig.ws_port, &watch.token).await.status, 200);
    let wrong = http_snapshot(rig.ws_port, "another-bearer-nobody-issued-5528").await;
    assert_eq!(wrong.status, 401, "{}", wrong.text());
    assert_eq!(error_of(&wrong), "unknown");
    // That was the twentieth guess: now both are held back.
    assert_eq!(http_snapshot(rig.ws_port, &watch.token).await.status, 429);
    assert_eq!(
        http_snapshot(rig.ws_port, "yet-another-bearer-1234")
            .await
            .status,
        429
    );
}

#[tokio::test]
async fn pairing_attempts_without_a_token_share_the_per_address_limit() {
    let rig = Rig::new().await;
    for n in 1..=20 {
        let resp = http_pair(rig.ws_port, "000000", "Watch").await;
        assert_eq!(resp.status, 400, "attempt {n}: {}", resp.text());
    }
    let resp = http_pair(rig.ws_port, "000000", "Watch").await;
    assert_eq!(resp.status, 429, "{}", resp.text());
    assert!(resp.header("Retry-After").is_some());
}

// ── a client that stalls is cut ───────────────────────────────────────────────

fn short_limits() -> WsLimits {
    WsLimits {
        handshake_timeout: Duration::from_millis(400),
        ..Default::default()
    }
}

/// Did the peer close `stream` within `within`, having sent nothing?
async fn cut_without_an_answer(stream: &mut TcpStream, within: Duration) -> bool {
    let (bytes, closed) = read_until_close(stream, within).await;
    closed && bytes.is_empty()
}

#[tokio::test]
async fn a_client_that_sends_a_partial_head_and_stalls_is_cut_at_the_handshake_timeout() {
    let rig = Rig::with_limits(short_limits()).await;
    let watch = mint_watch(&rig, "Watch");
    for (what, partial) in [
        ("half a request line", "POST /v1/watch/sn"),
        (
            "a request line only",
            "POST /v1/watch/snapshot HTTP/1.1\r\n",
        ),
        (
            "headers with no blank line",
            "POST /v1/watch/snapshot HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\n",
        ),
        ("a method only", "POS"),
    ] {
        let mut slow = TcpStream::connect(("127.0.0.1", rig.ws_port))
            .await
            .unwrap();
        slow.write_all(partial.as_bytes()).await.unwrap();
        assert!(
            cut_without_an_answer(&mut slow, Duration::from_secs(4)).await,
            "{what}: the connection was left open or answered"
        );
    }
    // The cut ones released their slots: the daemon still serves.
    assert_eq!(http_snapshot(rig.ws_port, &watch.token).await.status, 200);
}

#[tokio::test]
async fn a_client_that_sends_a_head_and_then_stalls_on_its_body_is_cut() {
    let rig = Rig::with_limits(short_limits()).await;
    let watch = mint_watch(&rig, "Watch");
    // Authenticated snapshot, and an unauthenticated pair: a body of 20 declared, 1 sent.
    for (path, token) in [(SNAPSHOT, Some(watch.token.as_str())), (PAIR, None)] {
        let mut lines = vec![
            "Host: x".to_string(),
            "Content-Type: application/json".to_string(),
            "Content-Length: 20".to_string(),
        ];
        if let Some(t) = token {
            lines.push(format!("Authorization: Bearer {t}"));
        }
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        let mut slow = TcpStream::connect(("127.0.0.1", rig.ws_port))
            .await
            .unwrap();
        slow.write_all(&request_with("POST", path, &lines, "{"))
            .await
            .unwrap();
        assert!(
            cut_without_an_answer(&mut slow, Duration::from_secs(4)).await,
            "{path}: a stalled body was left open or answered"
        );
    }
    assert_eq!(http_snapshot(rig.ws_port, &watch.token).await.status, 200);
}

#[tokio::test]
async fn a_client_that_trickles_bytes_cannot_stretch_the_deadline() {
    let rig = Rig::with_limits(short_limits()).await;
    let mut slow = TcpStream::connect(("127.0.0.1", rig.ws_port))
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let head = b"POST /v1/watch/snapshot HTTP/1.1\r\nHost: x\r\nX-Slow: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let mut cut = false;
    for byte in head {
        if slow.write_all(&[*byte]).await.is_err() {
            cut = true;
            break;
        }
        let _ = slow.flush().await;
        tokio::time::sleep(Duration::from_millis(60)).await;
        if started.elapsed() > Duration::from_secs(3) {
            break;
        }
    }
    let (bytes, closed) = read_until_close(&mut slow, Duration::from_secs(2)).await;
    assert!(
        cut || closed,
        "a trickling client held its connection past the deadline"
    );
    assert!(bytes.is_empty(), "a trickled request was answered");
}

// ── every answer's shape ──────────────────────────────────────────────────────

#[tokio::test]
async fn every_answer_is_json_no_store_connection_close_with_the_length_it_says() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    let phone = rig.mint_device("iPhone");
    let auth = format!("Authorization: Bearer {}", watch.token);
    let requests: Vec<(&str, Vec<u8>, u16)> = vec![
        (
            "snapshot 200",
            post(SNAPSHOT, Some(&watch.token), "{}"),
            200,
        ),
        (
            "unknown token 401",
            post(SNAPSHOT, Some("nobody"), "{}"),
            401,
        ),
        (
            "phone token 403",
            post(SNAPSHOT, Some(&phone.token), "{}"),
            403,
        ),
        ("unknown path 404", post("/v1/watch/zzz", None, "{}"), 404),
        (
            "GET 405",
            request_with("GET", SNAPSHOT, &["Host: x"], ""),
            405,
        ),
        (
            "no length 411",
            request_with(
                "POST",
                SNAPSHOT,
                &["Host: x", "Content-Type: application/json", &auth],
                "",
            ),
            411,
        ),
        (
            "text/plain 415",
            request_with(
                "POST",
                SNAPSHOT,
                &[
                    "Host: x",
                    "Content-Type: text/plain",
                    "Content-Length: 2",
                    &auth,
                ],
                "{}",
            ),
            415,
        ),
        ("bad pair 400", post(PAIR, None, "{}"), 400),
        (
            "bad code 400",
            post(PAIR, None, r#"{"code":"000000","name":"w"}"#),
            400,
        ),
        (
            "origin 403",
            request_with(
                "POST",
                SNAPSHOT,
                &[
                    "Host: x",
                    "Origin: http://x",
                    "Content-Type: application/json",
                    "Content-Length: 2",
                    &auth,
                ],
                "{}",
            ),
            403,
        ),
        ("big head 431", head_of_size(9_000, &watch.token), 431),
    ];
    for (what, req, status) in requests {
        let resp = exchange(rig.ws_port, &req).await;
        assert_eq!(resp.status, status, "{what}: {}", resp.text());
        assert_eq!(
            resp.header("Content-Type"),
            Some("application/json"),
            "{what}"
        );
        assert_eq!(resp.header("Cache-Control"), Some("no-store"), "{what}");
        assert_eq!(resp.header("Connection"), Some("close"), "{what}");
        assert_eq!(
            resp.header("Content-Length").map(str::to_string),
            Some(resp.body.len().to_string()),
            "{what}"
        );
        let _ = resp.json();
    }
}

#[tokio::test]
async fn a_snapshot_answer_names_its_version_time_features_addresses_and_frames() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    let before = now_ms();
    let resp = http_snapshot(rig.ws_port, &watch.token).await;
    let body = resp.json();
    assert_eq!(body["v"], 1);
    let as_of = body["as_of_ms"].as_u64().expect("as_of_ms");
    assert!(as_of >= before && as_of <= now_ms() + 1_000, "{as_of}");
    assert!(body["features"].is_array());
    assert!(body["addresses"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a == "127.0.0.1"));
    assert!(body["frames"].is_array());
}

// ── the WebSocket path is exactly what it was ─────────────────────────────────

#[tokio::test]
async fn a_phone_websocket_upgrade_still_works_even_on_a_watch_path() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    for path in ["/", "/v1/watch/snapshot", "/v1/watch/pair", "/v1/watch/"] {
        // An upgrade request is the handshake's, whatever its target says.
        let mut ws = Conn::try_ws(rig.ws_port, Some(&phone.token), path)
            .await
            .unwrap_or_else(|e| panic!("the upgrade on {path} failed: {e}"));
        ws.send(&Conn::hello(&[], false)).await;
        ws.next_matching("the Welcome", |m| matches!(m, ServerMsg::Welcome { .. }))
            .await;
        ws.sync().await;
        assert_eq!(ws.closed, None, "{path}");
    }
}

#[tokio::test]
async fn a_watch_token_on_the_websocket_upgrade_is_unauthorized_not_paired() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    for path in ["/", "/v1/watch/snapshot"] {
        let mut ws = Conn::try_ws(rig.ws_port, Some(&watch.token), path)
            .await
            .expect("the upgrade completes");
        assert_eq!(ws.expect_close().await, Some(CLOSE_UNAUTHORIZED), "{path}");
        let frames = ws.take_all();
        assert!(
            matches!(frames.as_slice(), [ServerMsg::Unauthorized { reason }] if reason == "not_paired"),
            "{path}: {frames:?}"
        );
    }
    // A watch has no live session: it was never connected.
    assert!(!rig.hub.is_connected(&watch.device_id));
}

#[tokio::test]
async fn a_plain_get_that_is_not_for_a_watch_path_is_answered_by_the_websocket_handshake_as_ever() {
    let rig = Rig::new().await;
    let probes: Vec<(&str, Vec<u8>)> = vec![
        ("GET /", request_with("GET", "/", &["Host: x"], "")),
        (
            "GET /v1/other",
            request_with("GET", "/v1/other", &["Host: x"], ""),
        ),
        // Prefix look-alikes are not `/v1/watch/…`.
        (
            "GET /v1/watch",
            request_with("GET", "/v1/watch", &["Host: x"], ""),
        ),
        (
            "GET /v1/watchdog",
            request_with("GET", "/v1/watchdog", &["Host: x"], ""),
        ),
        (
            "POST /",
            request_with("POST", "/", &["Host: x", "Content-Length: 2"], "{}"),
        ),
    ];
    let mut answers = Vec::new();
    for (what, req) in &probes {
        let raw = exchange_raw(rig.ws_port, req).await;
        let text = String::from_utf8_lossy(&raw).to_lowercase();
        assert!(
            !text.contains("cache-control") && !text.contains("application/json"),
            "{what} got a watch HTTP answer: {text}"
        );
        answers.push((*what, raw));
    }
    // All of them are the one handshake's answer.
    for (what, raw) in &answers[1..] {
        assert_eq!(
            String::from_utf8_lossy(raw),
            String::from_utf8_lossy(&answers[0].1),
            "{what} was answered differently from GET /"
        );
    }
    // What it was before the watch path existed: the handshake refuses a request
    // with no `Upgrade` and closes the connection without writing a response.
    // (Checked by sending the same probes with `route` forced to the handshake.)
    assert!(
        answers[0].1.is_empty(),
        "a non-upgrade GET / is now answered: {:?}",
        String::from_utf8_lossy(&answers[0].1)
    );
}

// ── nothing secret is logged ──────────────────────────────────────────────────

#[tokio::test]
async fn the_pairing_token_is_in_no_log_line_across_a_pairing_and_snapshots() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let code = get_code(&mut conn, &phone).await;
    let paired = http_pair(rig.ws_port, &code.code, "Watch").await;
    assert_eq!(paired.status, 200, "{}", paired.text());
    let token = paired.json()["token"].as_str().unwrap().to_string();

    for _ in 0..3 {
        assert_eq!(http_snapshot(rig.ws_port, &token).await.status, 200);
    }
    // The ways a token goes wrong are logged too, without the token.
    rig.registry
        .revoke(
            paired.json()["device_id"].as_str().unwrap(),
            RevokedBy::Operator,
        )
        .unwrap();
    assert_eq!(http_snapshot(rig.ws_port, &token).await.status, 401);
    let mut ws = rig.device_raw(&token).await;
    ws.expect_close().await;

    let logs = captured_logs();
    assert!(
        logs.contains("watch snapshot served"),
        "control: the snapshot logged its count, and this test can read the log"
    );
    assert!(!logs.contains(&token), "the pairing token is in the log");
    assert!(
        !logs.contains(&token_hash(&token)),
        "the token's hash is in the log"
    );
    assert!(
        !contains_digit_run(&logs, &code.code),
        "the code is in the log"
    );
    assert!(
        !logs.contains(&phone.minted.token),
        "the phone's token is in the log"
    );
}

// ── attach and act: the same head rules, and what only they refuse ───────────

/// A phone, iPad or satellite token is never a watch's, on either new target,
/// and nothing of the body is acted on.
#[tokio::test]
async fn attach_and_act_refuse_a_phone_ipad_or_satellite_token_as_not_a_watch() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    let ipad = rig
        .registry
        .redeem("iPad", DeviceKind::Ipad, None, None)
        .unwrap();
    let sat = rig
        .registry
        .redeem_with_egress(
            "kobe",
            DeviceKind::Satellite,
            None,
            Some(Egress::Personal),
            None,
        )
        .unwrap();
    let attach = json!({"host": "kobe", "tag": "cody-1"}).to_string();
    let act = json!({"type": "device_act_status", "host": "kobe", "action_ids": []}).to_string();
    for (what, token) in [
        ("phone", &phone.token),
        ("iPad", &ipad.token),
        ("satellite", &sat.token),
    ] {
        for (path, body) in [(ATTACH, &attach), (ACT, &act)] {
            let resp = exchange(rig.ws_port, &post(path, Some(token), body)).await;
            assert_eq!(resp.status, 403, "{what} {path}: {}", resp.text());
            assert_eq!(
                resp.json(),
                json!({"error": "not_a_watch"}),
                "{what} {path}"
            );
            assert!(resp.json().get("frames").is_none());
        }
    }
}

#[tokio::test]
async fn attach_and_act_refuse_a_missing_unknown_or_revoked_token() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    let attach = json!({"host": "kobe", "tag": "cody-1"}).to_string();
    let act = json!({"type": "device_act_status", "host": "kobe", "action_ids": []}).to_string();
    for (path, body) in [(ATTACH, &attach), (ACT, &act)] {
        for token in [None, Some("a-bearer-nobody-issued-4417")] {
            let resp = exchange(rig.ws_port, &post(path, token, body)).await;
            assert_eq!(resp.status, 401, "{path} {token:?}: {}", resp.text());
            assert_eq!(resp.json(), json!({"error": "unknown"}), "{path} {token:?}");
        }
    }
    rig.registry
        .revoke(&watch.device_id, RevokedBy::Operator)
        .unwrap();
    for (path, body) in [(ATTACH, &attach), (ACT, &act)] {
        let resp = exchange(rig.ws_port, &post(path, Some(&watch.token), body)).await;
        assert_eq!(resp.status, 401, "{path}: {}", resp.text());
        assert_eq!(resp.json(), json!({"error": "revoked"}), "{path}");
    }
}

#[tokio::test]
async fn attach_and_act_refuse_a_body_over_64_kib_on_its_declared_length() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    for path in [ATTACH, ACT] {
        let req = request_with(
            "POST",
            path,
            &[
                "Host: x",
                "Content-Type: application/json",
                "Content-Length: 70000",
                &format!("Authorization: Bearer {}", watch.token),
            ],
            "",
        );
        let resp = exchange(rig.ws_port, &req).await;
        assert_eq!(resp.status, 413, "{path}: {}", resp.text());
        assert_eq!(error_of(&resp), "body_too_large");
    }
}

#[test]
fn the_watch_may_send_exactly_four_act_verbs_and_be_given_six_attach_frame_types() {
    let mut verbs: Vec<&str> = WATCH_ACT_VERBS.to_vec();
    verbs.sort_unstable();
    assert_eq!(
        verbs,
        [
            "device_act_answer",
            "device_act_approve",
            "device_act_confirm",
            "device_act_status"
        ]
    );
    let mut frames: Vec<&str> = WATCH_ATTACH_FRAMES.to_vec();
    frames.sort_unstable();
    assert_eq!(
        frames,
        [
            "host_unavailable",
            "session_approval_card",
            "session_approval_stall",
            "session_attach_refused",
            "session_device_gate",
            "session_question_state",
        ]
    );
    // Never text: no transcript, no pane, no list of anything.
    for never in [
        "session_turns",
        "session_turn_delta",
        "session_turn_origin",
        "pane_content",
        "welcome",
    ] {
        assert!(!frames.contains(&never), "{never} is on the attach list");
    }
}

/// Mutation M11: a verb the watch may not send is refused before anything is
/// decoded or dispatched, whatever it is.
#[tokio::test]
async fn act_refuses_every_verb_not_on_the_watch_list_as_not_allowed() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    let proof = json!({"action_id": "3f1c2a3e-8b4d-4e5f-9a6b-7c8d9e0f1a2b",
                       "created_at_ms": now_ms(), "sig": "AAAA"});
    let refused = [
        json!({"type": "device_act_send", "host": "kobe", "tag": "cody-1", "text": "hi",
               "proof": proof}),
        json!({"type": "device_act_stop", "host": "kobe", "tag": "cody-1", "proof": proof}),
        json!({"type": "device_act_pair_watch", "nonce": fresh_nonce(), "proof": proof}),
        // A watch has no screen to change the Perri queue from.
        json!({"type": "device_act_perri_queue", "host": "kobe", "op": "hold",
               "repo": "example-org/app", "number": 1, "reason": "parked", "proof": proof}),
        json!({"type": "session_send", "tag": "cody-1", "text": "hi"}),
        json!({"type": "session_attach", "tag": "cody-1", "host": "kobe"}),
        json!({"type": "device_set_tier", "request_id": "r", "device": "x", "tier": "act"}),
        json!({"type": "device_revoke", "request_id": "r", "device": "x"}),
        json!({"type": "device_unpair_self"}),
        json!({"type": "ping"}),
        json!({"type": "a_verb_no_daemon_has"}),
        // The type is exact: no case folding, no padding.
        json!({"type": "Device_Act_Approve"}),
        json!({"type": "device_act_approve "}),
    ];
    for body in refused {
        let resp = exchange(
            rig.ws_port,
            &post(ACT, Some(&watch.token), &body.to_string()),
        )
        .await;
        assert_eq!(resp.status, 400, "{body}: {}", resp.text());
        assert_eq!(resp.json(), json!({"error": "not_allowed"}), "{body}");
    }
}

#[tokio::test]
async fn act_refuses_a_body_that_is_not_one_json_object_or_not_the_verb_it_names() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    for body in [
        "not json",
        "[]",
        "\"x\"",
        "42",
        "null",
        "{",
        "[{\"type\":\"device_act_status\"}]",
    ] {
        let resp = exchange(rig.ws_port, &post(ACT, Some(&watch.token), body)).await;
        assert_eq!(resp.status, 400, "{body}: {}", resp.text());
        assert_eq!(error_of(&resp), "malformed", "{body}");
    }
    // A listed verb with fields it cannot be decoded from is malformed, and a
    // body with no type names no verb at all.
    for body in [
        json!({"type": "device_act_approve"}),
        json!({"type": "device_act_status", "host": 7}),
        json!({"type": "device_act_confirm", "grant_id": "g"}),
        json!({"type": "device_act_answer", "host": "kobe"}),
    ] {
        let resp = exchange(
            rig.ws_port,
            &post(ACT, Some(&watch.token), &body.to_string()),
        )
        .await;
        assert_eq!(resp.status, 400, "{body}: {}", resp.text());
        assert_eq!(error_of(&resp), "malformed", "{body}");
    }
    let resp = exchange(
        rig.ws_port,
        &post(
            ACT,
            Some(&watch.token),
            &json!({"host": "kobe"}).to_string(),
        ),
    )
    .await;
    assert_eq!(resp.status, 400, "{}", resp.text());
    assert!(
        ["malformed", "not_allowed"].contains(&error_of(&resp).as_str()),
        "{}",
        resp.text()
    );
}

#[tokio::test]
async fn attach_needs_a_host_and_a_tag_of_one_to_255_bytes_each() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    let long = "a".repeat(256);
    for body in [
        json!({}),
        json!({"host": "kobe"}),
        json!({"tag": "cody-1"}),
        json!({"host": "", "tag": "cody-1"}),
        json!({"host": "kobe", "tag": ""}),
        json!({"host": long, "tag": "cody-1"}),
        json!({"host": "kobe", "tag": long}),
        json!({"host": 7, "tag": "cody-1"}),
        json!({"host": "kobe", "tag": null}),
        json!({"host": ["kobe"], "tag": "cody-1"}),
    ] {
        let resp = exchange(
            rig.ws_port,
            &post(ATTACH, Some(&watch.token), &body.to_string()),
        )
        .await;
        assert_eq!(resp.status, 400, "{body}: {}", resp.text());
        assert_eq!(resp.json(), json!({"error": "malformed"}), "{body}");
    }
    for body in ["[]", "not json", "null", "\"kobe\""] {
        let resp = exchange(rig.ws_port, &post(ATTACH, Some(&watch.token), body)).await;
        assert_eq!(resp.status, 400, "{body}: {}", resp.text());
        assert_eq!(error_of(&resp), "malformed", "{body}");
    }
    // Control: 255 bytes is within bounds (a host nobody runs is simply unavailable).
    let edge = "a".repeat(255);
    let resp = exchange(
        rig.ws_port,
        &post(
            ATTACH,
            Some(&watch.token),
            &json!({"host": edge, "tag": edge}).to_string(),
        ),
    )
    .await;
    assert_eq!(resp.status, 200, "{}", resp.text());
}

#[tokio::test]
async fn an_attach_to_a_host_that_is_not_connected_is_complete_with_host_unavailable_only() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    let started = std::time::Instant::now();
    let resp = exchange(
        rig.ws_port,
        &post(
            ATTACH,
            Some(&watch.token),
            &json!({"host": "nowhere", "tag": "cody-1"}).to_string(),
        ),
    )
    .await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let body = resp.json();
    assert_eq!(body["v"], 1);
    assert!(body["as_of_ms"].as_u64().is_some(), "{body}");
    assert_eq!(body["complete"], true, "{body}");
    let frames = body["frames"].as_array().expect("frames");
    assert_eq!(types_of(frames), ["host_unavailable"], "{body}");
    assert_eq!(frames[0]["host"], "nowhere");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "an answer that needed no host waited {:?}",
        started.elapsed()
    );
    // Every answer is JSON, no-store, closed.
    assert_eq!(resp.header("Cache-Control"), Some("no-store"));
    assert_eq!(resp.header("Connection"), Some("close"));
}

/// The two things a watch asks for, as bodies the daemon answers at once: an
/// attach (to a host that is not there) and an act (refused as a bad request:
/// the count is what is measured, not the verb).
fn read_and_act_requests(token: &str) -> (Vec<u8>, Vec<u8>) {
    let attach = post(
        ATTACH,
        Some(token),
        &json!({"host": "nowhere", "tag": "cody-1"}).to_string(),
    );
    let act = post(ACT, Some(token), &json!({"type": "ping"}).to_string());
    (attach, act)
}

#[tokio::test]
async fn snapshot_and_attach_share_thirty_reads_a_minute_and_an_answer_is_not_one_of_them() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Busy Watch");
    let (attach, act) = read_and_act_requests(&watch.token);
    for n in 1..=15 {
        assert_eq!(
            http_snapshot(rig.ws_port, &watch.token).await.status,
            200,
            "snapshot {n}"
        );
        assert_eq!(
            exchange(rig.ws_port, &attach).await.status,
            200,
            "attach {n}"
        );
    }
    // The thirty-first read is over the budget, whichever kind it is.
    let resp = exchange(rig.ws_port, &attach).await;
    assert_eq!(resp.status, 429, "{}", resp.text());
    assert!(resp.header("Retry-After").is_some());
    assert_eq!(http_snapshot(rig.ws_port, &watch.token).await.status, 429);
    // But the watch's answer is still taken: an act is its own budget, so
    // reading can never make an answer a 429.
    let resp = exchange(rig.ws_port, &act).await;
    assert_eq!(resp.status, 400, "answered, not limited: {}", resp.text());
}

#[tokio::test]
async fn acts_have_their_own_thirty_a_minute_and_reads_are_still_served_past_them() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Answering Watch");
    let (attach, act) = read_and_act_requests(&watch.token);
    for n in 1..=30 {
        let resp = exchange(rig.ws_port, &act).await;
        assert_eq!(resp.status, 400, "act {n}: {}", resp.text());
    }
    let resp = exchange(rig.ws_port, &act).await;
    assert_eq!(resp.status, 429, "{}", resp.text());
    assert!(resp.header("Retry-After").is_some());
    // Reads are untouched by the acts.
    assert_eq!(http_snapshot(rig.ws_port, &watch.token).await.status, 200);
    assert_eq!(exchange(rig.ws_port, &attach).await.status, 200);
}

#[tokio::test]
async fn one_watchs_budgets_are_not_another_watchs() {
    let rig = Rig::new().await;
    let (busy, other) = (mint_watch(&rig, "Busy"), mint_watch(&rig, "Other"));
    let (attach, act) = read_and_act_requests(&busy.token);
    for _ in 0..30 {
        exchange(rig.ws_port, &attach).await;
        exchange(rig.ws_port, &act).await;
    }
    assert_eq!(exchange(rig.ws_port, &attach).await.status, 429);
    assert_eq!(exchange(rig.ws_port, &act).await.status, 429);
    let (attach, act) = read_and_act_requests(&other.token);
    assert_eq!(exchange(rig.ws_port, &attach).await.status, 200);
    assert_eq!(exchange(rig.ws_port, &act).await.status, 400);
}

/// The verbs on the list are dispatched like a paired phone's, so a watch that
/// does not hold Act is refused the way a phone on Watch is: `not_act`, a
/// result for its action id, 200 and nothing pending.
#[tokio::test]
async fn a_listed_act_verb_from_a_watch_that_does_not_hold_act_is_refused_not_act_with_a_result() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    let id_a = fresh_action_id();
    let id_b = fresh_action_id();
    let proof = |id: &str| json!({"action_id": id, "created_at_ms": now_ms(), "sig": "AAAA"});
    let bodies = [
        (
            id_a.clone(),
            json!({"type": "device_act_approve", "host": "kobe", "tag": "cody-1",
                   "card_id": "A".repeat(43), "card_digest": "A".repeat(43),
                   "nonce": "A".repeat(22), "answer": "deny", "proof": proof(&id_a)}),
        ),
        (
            id_b.clone(),
            json!({"type": "device_act_answer", "host": "kobe", "tag": "cody-1",
                   "turn_id": "t1", "block_index": 0, "option_index": 0,
                   "option_label": "Yes", "proof": proof(&id_b)}),
        ),
    ];
    for (id, body) in bodies {
        let resp = exchange(
            rig.ws_port,
            &post(ACT, Some(&watch.token), &body.to_string()),
        )
        .await;
        assert_eq!(resp.status, 200, "{body}: {}", resp.text());
        let answer = resp.json();
        assert_eq!(answer["v"], 1, "{answer}");
        assert_eq!(answer["pending"], false, "{answer}");
        let frames = answer["frames"].as_array().expect("frames");
        let result = frames
            .iter()
            .find(|f| f["type"] == "device_act_result" && f["action_id"] == id.as_str())
            .unwrap_or_else(|| panic!("no result for {id}: {answer}"));
        assert_eq!(result["state"], "refused", "{result}");
        assert_eq!(result["reason"], "not_act", "{result}");
        // Only what answers the request: never anything else a session writes.
        for f in frames {
            assert!(
                ["device_act_state", "device_act_result", "error"]
                    .contains(&f["type"].as_str().unwrap_or("?")),
                "{f}"
            );
        }
    }
}
