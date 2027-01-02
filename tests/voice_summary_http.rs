//! `POST /v1/voice/summary` on the device listener's own port, from outside:
//! raw HTTP/1.1 over a loopback socket against a real daemon front end
//! (`tests/support/ws_rig.rs`), the transport rules of the watch's HTTP path
//! (`tests/watch_http.rs`, `docs/device-watch.md`) and the voice route's own:
//! only a phone or an iPad is served, 20 requests a minute a device, and a
//! summary that cannot be built in time is 503, not a hang.
//!
//! What the summary carries is `tests/voice_summary_profile.rs`; how it is
//! built is the unit tests in `src/ipc/voice_summary.rs`.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use nostromo::data::perri_queue::PrQueueSnapshot;
use nostromo::ipc::devices::{DeviceKind, Egress, RevokedBy};
use nostromo::ipc::perri_state::build_perri_state;
use nostromo::ipc::protocol::ServerMsg;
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
#[path = "support/tls_rig.rs"]
mod tls_rig;
#[path = "support/watch_waiting.rs"]
mod waiting;
use tls_rig::*;

const VOICE: &str = "/v1/voice/summary";

/// The refusal a plaintext request from the network gets under `require_tls`,
/// as THE WIRE writes it (`tests/fixtures/tls/http-426-tls-required.txt`).
const REFUSAL: &[u8] = b"HTTP/1.1 426 Upgrade Required\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nConnection: close\r\nX-Nostromo-Refused: tls_required\r\nContent-Length: 24\r\n\r\n{\"error\":\"tls_required\"}";

async fn voice(port: u16, token: &str) -> Http {
    exchange(port, &post(VOICE, Some(token), "{}")).await
}

fn ipad(rig: &Rig) -> Minted {
    let r = rig
        .registry
        .redeem("iPad", DeviceKind::Ipad, None, None)
        .expect("an iPad record");
    Minted {
        device_id: r.device_id,
        token: r.token,
        name: r.name,
    }
}

fn of_kind(rig: &Rig, name: &str, kind: DeviceKind) -> Minted {
    let r = rig
        .registry
        .redeem_with_egress(name, kind, None, Some(Egress::Personal), None)
        .unwrap_or_else(|e| panic!("a {kind:?} record: {e}"));
    Minted {
        device_id: r.device_id,
        token: r.token,
        name: r.name,
    }
}

// ── who is served ─────────────────────────────────────────────────────────────

/// Mutation: the kind test on the voice path (`is_phone_or_ipad`) removed, or
/// the voice target absent from the match that serves it.
#[tokio::test]
async fn a_phone_token_gets_a_voice_summary_with_the_voice_profile() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    let before = now_ms();
    let resp = voice(rig.ws_port, &phone.token).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let body = resp.json();
    assert_eq!(body["v"], 1);
    assert_eq!(body["profile"], "voice");
    let as_of = body["as_of_ms"].as_u64().expect("as_of_ms");
    assert!(as_of >= before && as_of <= now_ms() + 1_000, "{as_of}");
    for group in ["now", "waiting", "decisions"] {
        assert_eq!(body[group]["count"], 0, "{group}: {body}");
        assert_eq!(body[group]["items"], json!([]), "{group}: {body}");
    }
    // No push engine on this primary: the badge is null, and present.
    assert!(
        body.as_object().unwrap().get("badge") == Some(&json!(null)),
        "{body}"
    );
    assert_eq!(body["not_in_badge"], json!({"problems": 0, "private": 0}));
    assert!(body["mother"]["held"]["items"].is_array(), "{body}");
    assert!(body["activity"]["sessions_working"].is_number(), "{body}");
    assert!(body["stale_hosts"].is_array(), "{body}");
    // Nothing has been listed or fetched, and the answer says so.
    assert_eq!(body["jobs_current"], false, "{body}");
    assert_eq!(body["reviews_current"], false, "{body}");
}

#[tokio::test]
async fn an_ipad_token_gets_a_voice_summary_too() {
    let rig = Rig::new().await;
    let ipad = ipad(&rig);
    let resp = voice(rig.ws_port, &ipad.token).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    assert_eq!(resp.json()["profile"], "voice");
}

#[tokio::test]
async fn a_watch_satellite_apple_tv_or_unknown_kind_token_is_forbidden_not_a_phone_and_gets_nothing(
) {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    let sat = of_kind(&rig, "kobe", DeviceKind::Satellite);
    let tv = of_kind(&rig, "Living Room", DeviceKind::AppleTv);
    let future = of_kind(&rig, "Newer", DeviceKind::Unknown);
    for (what, token) in [
        ("watch", &watch.token),
        ("satellite", &sat.token),
        ("appletv", &tv.token),
        ("unknown kind", &future.token),
    ] {
        let resp = voice(rig.ws_port, token).await;
        assert_eq!(resp.status, 403, "{what}: {}", resp.text());
        assert_eq!(resp.json(), json!({"error": "not_a_phone"}), "{what}");
    }
    // A refused kind was not marked seen.
    let (devices, _) = rig.registry.summaries(|_| false);
    assert!(devices.iter().all(|d| d.last_seen_at.is_none()));
}

/// The two surfaces are not interchangeable: a phone is still not a watch, and
/// a watch is still served its own snapshot.
#[tokio::test]
async fn the_watch_paths_still_refuse_a_phone_and_still_serve_a_watch() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    let watch = mint_watch(&rig, "Watch");
    let resp = http_snapshot(rig.ws_port, &phone.token).await;
    assert_eq!(resp.status, 403, "{}", resp.text());
    assert_eq!(resp.json(), json!({"error": "not_a_watch"}));
    assert_eq!(http_snapshot(rig.ws_port, &watch.token).await.status, 200);
}

#[tokio::test]
async fn a_missing_unknown_or_malformed_token_is_unauthorized_unknown() {
    let rig = Rig::new().await;
    let cases: Vec<Vec<&str>> = vec![
        vec![],
        vec!["Authorization: Bearer not-a-token-this-server-ever-issued"],
        vec!["Authorization: Bearer "],
        vec!["Authorization: Basic Zm9vOmJhcg=="],
    ];
    for extra in cases {
        let mut lines = vec![
            "Host: x",
            "Content-Type: application/json",
            "Content-Length: 2",
        ];
        lines.extend(extra.iter().copied());
        let resp = exchange(rig.ws_port, &request_with("POST", VOICE, &lines, "{}")).await;
        assert_eq!(resp.status, 401, "{extra:?}: {}", resp.text());
        assert_eq!(resp.json(), json!({"error": "unknown"}), "{extra:?}");
    }
}

#[tokio::test]
async fn a_revoked_phone_token_is_unauthorized_revoked_and_not_unknown() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    assert_eq!(voice(rig.ws_port, &phone.token).await.status, 200);
    rig.registry
        .revoke(&phone.device_id, RevokedBy::Operator)
        .unwrap();
    let resp = voice(rig.ws_port, &phone.token).await;
    assert_eq!(resp.status, 401, "{}", resp.text());
    assert_eq!(resp.json(), json!({"error": "revoked"}));
}

// ── the request head ──────────────────────────────────────────────────────────

#[tokio::test]
async fn any_origin_header_is_forbidden() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    let req = request_with(
        "POST",
        VOICE,
        &[
            "Host: 127.0.0.1",
            "Origin: http://evil.example",
            "Content-Type: application/json",
            "Content-Length: 2",
            &format!("Authorization: Bearer {}", phone.token),
        ],
        "{}",
    );
    let resp = exchange(rig.ws_port, &req).await;
    assert_eq!(resp.status, 403, "{}", resp.text());
    assert_eq!(resp.error(), "origin");
    // Control: the same request without it is served.
    assert_eq!(voice(rig.ws_port, &phone.token).await.status, 200);
}

#[tokio::test]
async fn every_method_but_post_is_method_not_allowed_with_an_allow_header() {
    let rig = Rig::new().await;
    for method in ["GET", "PUT", "DELETE", "PATCH", "OPTIONS"] {
        let resp = exchange(rig.ws_port, &request_with(method, VOICE, &["Host: x"], "")).await;
        assert_eq!(resp.status, 405, "{method}: {}", resp.text());
        assert_eq!(resp.header("Allow"), Some("POST"), "{method}");
        assert_eq!(resp.error(), "method_not_allowed", "{method}");
    }
}

#[tokio::test]
async fn an_unknown_voice_target_is_not_found_and_a_query_string_is_not_a_credential() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    for path in [
        "/v1/voice/other",
        "/v1/voice/",
        "/v1/voice/summary/",
        "/v1/voice/Summary",
        "/v1/voice/summary?x=1",
        &format!("/v1/voice/summary?token={}", phone.token),
    ] {
        let resp = exchange(rig.ws_port, &post(path, Some(&phone.token), "{}")).await;
        assert_eq!(resp.status, 404, "{path}: {}", resp.text());
        assert_eq!(resp.error(), "not_found");
    }
}

#[tokio::test]
async fn a_body_that_is_not_json_is_unsupported_media_type_and_not_an_object_is_a_bad_request() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    let auth = format!("Authorization: Bearer {}", phone.token);
    for content_type in [
        "Content-Type: text/plain",
        "Content-Type: application/jsonx",
    ] {
        let resp = exchange(
            rig.ws_port,
            &request_with(
                "POST",
                VOICE,
                &["Host: x", content_type, "Content-Length: 2", &auth],
                "{}",
            ),
        )
        .await;
        assert_eq!(resp.status, 415, "{content_type}: {}", resp.text());
        assert_eq!(resp.error(), "unsupported_media_type");
    }
    for body in ["not json", "[]", "\"x\"", "42", "null", "{"] {
        let resp = exchange(rig.ws_port, &post(VOICE, Some(&phone.token), body)).await;
        assert_eq!(resp.status, 400, "{body}: {}", resp.text());
        assert_eq!(resp.error(), "malformed");
    }
}

#[tokio::test]
async fn a_missing_or_negative_day_start_and_unknown_keys_are_all_served() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    for body in [
        json!({}),
        json!({"v": 1}),
        json!({"v": 1, "day_start_ms": 1_797_228_000_000i64}),
        json!({"v": 1, "day_start_ms": -5}),
        json!({"profile": "full", "include_text": true, "anything": [1, 2]}),
    ] {
        let resp = exchange(
            rig.ws_port,
            &post(VOICE, Some(&phone.token), &body.to_string()),
        )
        .await;
        assert_eq!(resp.status, 200, "{body}: {}", resp.text());
        assert_eq!(resp.json()["profile"], "voice", "{body}");
    }
}

#[tokio::test]
async fn every_voice_answer_is_json_no_store_connection_close_with_the_length_it_says() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    let watch = mint_watch(&rig, "Watch");
    let requests: Vec<(&str, Vec<u8>, u16)> = vec![
        ("200", post(VOICE, Some(&phone.token), "{}"), 200),
        ("401", post(VOICE, Some("nobody"), "{}"), 401),
        ("403", post(VOICE, Some(&watch.token), "{}"), 403),
        ("404", post("/v1/voice/zzz", None, "{}"), 404),
        ("405", request_with("GET", VOICE, &["Host: x"], ""), 405),
        ("400", post(VOICE, Some(&phone.token), "[]"), 400),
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

// ── rate limit ────────────────────────────────────────────────────────────────

/// Mutation: `VOICE_REQUESTS_PER_MINUTE` other than 20, or the voice target
/// counted in the watch's read budget (30).
#[tokio::test]
async fn the_twenty_first_request_in_a_minute_is_too_many_with_a_retry_after() {
    let rig = Rig::new().await;
    let busy = rig.mint_device("Busy iPhone");
    let other = rig.mint_device("Quiet iPhone");
    for n in 1..=20 {
        let resp = voice(rig.ws_port, &busy.token).await;
        assert_eq!(resp.status, 200, "request {n}: {}", resp.text());
    }
    let resp = voice(rig.ws_port, &busy.token).await;
    assert_eq!(resp.status, 429, "{}", resp.text());
    assert_eq!(resp.error(), "rate_limited");
    let retry: u64 = resp
        .header("Retry-After")
        .expect("a Retry-After")
        .parse()
        .expect("whole seconds");
    assert!((1..=60).contains(&retry), "{retry}");
    // The allowance is per device.
    assert_eq!(voice(rig.ws_port, &other.token).await.status, 200);
}

// ── the WebSocket path is exactly what it was ─────────────────────────────────

/// Mutation: the voice prefix routed as HTTP even with an `Upgrade`.
#[tokio::test]
async fn a_phone_websocket_upgrade_on_a_voice_path_still_goes_to_the_websocket_handshake() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    for path in ["/v1/voice/summary", "/v1/voice/", "/v1/voice/other"] {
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
async fn a_plain_get_that_is_not_for_a_voice_target_is_answered_by_the_handshake_as_ever() {
    let rig = Rig::new().await;
    for path in ["/v1/voice", "/v1/voicemail", "/v1/voiced/summary"] {
        let raw = exchange_raw(rig.ws_port, &request_with("GET", path, &["Host: x"], "")).await;
        let text = String::from_utf8_lossy(&raw).to_lowercase();
        assert!(
            !text.contains("cache-control") && !text.contains("application/json"),
            "GET {path} got a voice HTTP answer: {text}"
        );
    }
}

/// The voice request is not a live connection of the device.
#[tokio::test]
async fn a_voice_summary_does_not_connect_the_device() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    assert_eq!(voice(rig.ws_port, &phone.token).await.status, 200);
    assert!(!rig.hub.is_connected(&phone.device_id));
}

// ── TLS ───────────────────────────────────────────────────────────────────────

/// A rig with `require_tls` on whose loopback peers count as the network.
async fn refusing_rig() -> (Rig, nostromo::ipc::tls::Identity) {
    let rig = Rig::new().await;
    let id = secure(&rig);
    rig.hub.set_require_tls(true);
    rig.hub.treat_loopback_as_network();
    (rig, id)
}

/// Mutation: the voice path served before the `require_tls` gate.
#[tokio::test]
async fn with_require_tls_plaintext_gets_exactly_the_426_and_tls_is_served() {
    let (rig, id) = refusing_rig().await;
    let phone = rig.mint_device("iPhone");
    let raw = plain_exchange_raw(rig.ws_port, &post(VOICE, Some(&phone.token), "{}")).await;
    assert_eq!(raw, REFUSAL, "{}", String::from_utf8_lossy(&raw));

    // Control: the same request over pinned TLS on the same port is served.
    let resp = tls_exchange(
        rig.ws_port,
        id.pin(),
        &post(VOICE, Some(&phone.token), "{}"),
    )
    .await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    assert_eq!(resp.json()["profile"], "voice");
}

#[tokio::test]
async fn a_voice_summary_over_tls_never_accepts_an_origin_either() {
    let (rig, id) = refusing_rig().await;
    let phone = rig.mint_device("iPhone");
    let req = request_with(
        "POST",
        VOICE,
        &[
            "Host: x",
            "Origin: http://evil.example",
            "Content-Type: application/json",
            "Content-Length: 2",
            &format!("Authorization: Bearer {}", phone.token),
        ],
        "{}",
    );
    let resp = tls_exchange(rig.ws_port, id.pin(), &req).await;
    assert_eq!(resp.status, 403, "{}", resp.text());
}

// ── a summary that cannot be built in time ────────────────────────────────────

/// The longest the lock is held if no release is ever signalled, so that a
/// daemon which waits for it fails the test and does not hang it.
const HOLD_FALLBACK: Duration = Duration::from_secs(30);

/// Hold the session manager's lock from another thread until the returned
/// sender is signalled: the device's session waits on it, so the view cannot be
/// built meanwhile, as seen from outside. The thread returns whether it was the
/// signal that released the lock, and not [`HOLD_FALLBACK`] running out.
fn hold_session_manager(rig: &Rig) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<bool>) {
    let mgr = Arc::clone(&rig.session_mgr);
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let guard = mgr.lock().unwrap_or_else(|e| e.into_inner());
        ready_tx.send(()).unwrap();
        let signalled = release_rx.recv_timeout(HOLD_FALLBACK).is_ok();
        drop(guard);
        signalled
    });
    ready_rx.recv().unwrap();
    (release_tx, handle)
}

/// Mutation: the voice limit unused (the summary waits as long as the session
/// does), or the timeout answered as anything but 503 `summary_unavailable`.
/// The view stays blocked until the answer has arrived: the 503 is given while
/// it is still blocked, however slow the machine.
///
/// No satellite is connected: its connection polls the session manager on a
/// runtime worker, and a worker stuck on the held lock can stall every timer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_summary_its_view_cannot_finish_in_time_is_503_summary_unavailable_and_never_hangs() {
    let rig = Rig::with_limits(WsLimits {
        // Far more than an unhindered summary takes on a loaded machine: the
        // control requests are under this limit too.
        voice_summary_limit: Duration::from_secs(5),
        ..Default::default()
    })
    .await;
    let phone = rig.mint_device("iPhone");
    // Control: unhindered, it is served.
    assert_eq!(voice(rig.ws_port, &phone.token).await.status, 200);

    let (release, held) = hold_session_manager(&rig);
    // Not `voice`: its read bound is no longer than the limit being waited out.
    // This one ends before the holder's fallback does.
    let mut stream = TcpStream::connect(("127.0.0.1", rig.ws_port))
        .await
        .expect("connect");
    stream
        .write_all(&post(VOICE, Some(&phone.token), "{}"))
        .await
        .expect("send the request");
    let (raw, closed) = read_until_close(&mut stream, Duration::from_secs(20)).await;
    // Only now, with the answer in hand (or given up on), is the view unblocked.
    let _ = release.send(());
    assert!(
        held.join().unwrap(),
        "the lock was released by the fallback, not after the answer"
    );
    assert!(closed, "the summary hung instead of being answered");
    let resp = parse_response(raw);
    assert_eq!(resp.status, 503, "{}", resp.text());
    assert_eq!(resp.json(), json!({"error": "summary_unavailable"}));
    assert!(
        resp.text()
            .starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
        "{}",
        resp.text()
    );

    // The daemon is as it was.
    assert_eq!(voice(rig.ws_port, &phone.token).await.status, 200);
}

// ── what the answer knows: a zero may only be spoken from current facts ───────

/// `(jobs_current, reviews_current)` as the route answers `token`.
async fn currency(rig: &Rig, token: &str) -> (bool, bool) {
    let resp = voice(rig.ws_port, token).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let body = resp.json();
    let flag = |k: &str| {
        body[k]
            .as_bool()
            .unwrap_or_else(|| panic!("{k} is a bool, always sent: {body}"))
    };
    (flag("jobs_current"), flag("reviews_current"))
}

async fn jobs_current(rig: &Rig, token: &str) -> bool {
    currency(rig, token).await.0
}

#[tokio::test]
async fn jobs_are_current_only_while_the_latest_mother_list_succeeded_in_full() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    let primary = PrimaryState::wire(&rig);

    assert!(!jobs_current(&rig, &phone.token).await, "never listed");
    primary.feed.publish_failure("mother: command not found");
    assert!(
        !jobs_current(&rig, &phone.token).await,
        "failed before any success"
    );
    primary.feed.publish_jobs(vec![]);
    assert!(jobs_current(&rig, &phone.token).await, "listed, and empty");
    primary.feed.publish_failure("mother list timed out");
    assert!(
        !jobs_current(&rig, &phone.token).await,
        "listed, then the latest failed"
    );
    primary.feed.publish_jobs(vec![]);
    assert!(jobs_current(&rig, &phone.token).await, "listed again");
    let ticket = primary.feed.begin();
    assert!(primary.feed.publish_jobs_counted_at(ticket, vec![], 1));
    assert!(
        !jobs_current(&rig, &phone.token).await,
        "a job that could not be read"
    );
    let ticket = primary.feed.begin();
    assert!(primary.feed.publish_jobs_counted_at(ticket, vec![], 0));
    assert!(jobs_current(&rig, &phone.token).await, "all read again");
}

#[tokio::test]
async fn without_a_push_engine_reviews_are_never_current() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    assert_eq!(currency(&rig, &phone.token).await, (false, false));
}

/// A review-queue frame as the daemon's builder makes it over a fetched queue,
/// `failing` when the latest fetch did not succeed.
fn queue_frame(host: Option<&str>, failing: bool) -> ServerMsg {
    let snapshot = PrQueueSnapshot {
        generated_at: Some(Utc::now()),
        stale: failing,
        error: failing.then(|| "GitHub search failed".into()),
        ..Default::default()
    };
    let mut frame = build_perri_state("f-00000000", Some(&snapshot), None, None);
    if let ServerMsg::PerriState { host: h, .. } = &mut frame {
        *h = host.map(str::to_string);
    }
    frame
}

#[tokio::test]
async fn reviews_are_current_over_the_route_only_while_the_queue_is() {
    let rig = Rig::new().await;
    let engine = waiting::start_engine(&rig);
    let phone = rig.mint_device("iPhone");
    assert!(!currency(&rig, &phone.token).await.1, "never fetched");
    engine.ingest(queue_frame(None, false), Utc::now());
    assert!(currency(&rig, &phone.token).await.1, "fetched");
    engine.ingest(queue_frame(None, true), Utc::now());
    assert!(
        !currency(&rig, &phone.token).await.1,
        "the latest fetch failed"
    );
}

/// A satellite's staleness survives its uplink and the primary's ingest, for a
/// personal host and for a work one (whose frames are metadata only).
#[tokio::test]
async fn a_satellites_stale_queue_makes_the_primarys_reviews_not_current() {
    for (name, egress) in [
        (waiting::SAT, Egress::Personal),
        (waiting::WORK_SAT, Egress::Work),
    ] {
        let rig = Rig::new().await;
        let engine = waiting::start_engine(&rig);
        let phone = rig.mint_device("iPhone");
        engine.ingest(queue_frame(None, false), Utc::now());
        let mut sat = RawSat::connect(&rig, name, egress).await;
        for failing in [false, true, false] {
            sat.publish(queue_frame(Some(name), failing)).await;
            let (engine, id) = (engine.clone(), phone.device_id.clone());
            Rig::wait_until("the satellite's queue frame to be taken in", move || {
                engine.voice_waiting(&id, Utc::now()).reviews_current != failing
            })
            .await;
        }
        assert!(
            currency(&rig, &phone.token).await.1,
            "{name}: healthy again"
        );
    }
}

// ── nothing secret is logged ──────────────────────────────────────────────────

#[tokio::test]
async fn the_token_is_in_no_log_line_across_voice_summaries_and_their_refusals() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    let watch = mint_watch(&rig, "Watch");
    for _ in 0..3 {
        assert_eq!(voice(rig.ws_port, &phone.token).await.status, 200);
    }
    assert_eq!(voice(rig.ws_port, &watch.token).await.status, 403);
    rig.registry
        .revoke(&phone.device_id, RevokedBy::Operator)
        .unwrap();
    assert_eq!(voice(rig.ws_port, &phone.token).await.status, 401);

    let logs = captured_logs();
    assert!(
        logs.contains("voice summary served"),
        "control: a served summary logs its counts, and this test can read the log"
    );
    for (what, token) in [("phone", &phone.token), ("watch", &watch.token)] {
        assert!(
            !logs.contains(token.as_str()),
            "the {what} token is in the log"
        );
        assert!(
            !logs.contains(&token_hash(token)),
            "the {what} token's hash is in the log"
        );
    }
}
