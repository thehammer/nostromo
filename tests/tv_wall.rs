//! `POST /v1/tv/wall` end to end (TP2, `docs/device-tv.md` T5 and T6): raw
//! HTTP/1.1 over a loopback socket against a real daemon front end
//! (`tests/support/ws_rig.rs`), a tempdir registry, a real satellite uplink
//! (`RawSat`) feeding the primary's view, and a paired Apple TV minted in the
//! registry (how a TV is paired is `tests/tv_pairing.rs`).
//!
//! What these pin, from outside: only an Apple TV's token is served and at 90
//! requests a minute; the answer is the T5 shape and nothing more; a host
//! shows what its level allows (the primary names, a satellite counts until
//! named); a profile change reaches the next poll; a TV can ask for less
//! (`privacy`) and for nothing else; `after` answers `unchanged`; an offline
//! satellite is a grey column that never counts; and no word the wall is not
//! allowed to send (a decision's prompt, a job's question, a project path)
//! reaches the TV at any level.
//!
//! The builder's own rules over canned views are the unit tests in
//! `src/ipc/tv_wall/tests.rs` and `src/ipc/glance/tests.rs`.
//!
//! Every test carries a `// Bites:` line: the change to the daemon that would
//! make it fail. Placeholders only: hosts `host-b`, `host-c`; nothing real.

use std::time::{Duration, Instant};

use nostromo::ipc::devices::{DeviceKind, Egress, Level, RevokedBy, SatelliteAdmin, TvProfile};
use nostromo::ipc::protocol::{FocusMeta, ServerMsg};
use serde_json::{json, Value};

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;
#[path = "support/watch_rig.rs"]
mod watch;
use watch::*;

const WALL: &str = "/v1/tv/wall";
const UNPAIR: &str = "/v1/tv/unpair";

// ── set-up ────────────────────────────────────────────────────────────────────

/// A paired Apple TV, minted in the registry (set-up for tests about the wall,
/// not about pairing).
fn new_tv(rig: &Rig, name: &str) -> Minted {
    let r = rig
        .registry
        .redeem(name, DeviceKind::AppleTv, None, None)
        .expect("an Apple TV record");
    Minted {
        device_id: r.device_id,
        token: r.token,
        name: r.name,
    }
}

fn of_kind(rig: &Rig, name: &str, kind: DeviceKind) -> Minted {
    let r = rig
        .registry
        .redeem_with_egress(
            name,
            kind,
            (kind == DeviceKind::Satellite).then_some(SatelliteAdmin::RevokeOnly),
            Some(Egress::Personal),
            None,
        )
        .unwrap_or_else(|e| panic!("a {kind:?} record: {e}"));
    Minted {
        device_id: r.device_id,
        token: r.token,
        name: r.name,
    }
}

async fn ask(port: u16, token: &str, body: &Value) -> Http {
    exchange(port, &post(WALL, Some(token), &body.to_string())).await
}

/// A wall that must have been served.
async fn wall_with(rig: &Rig, tv: &Minted, body: &Value) -> Value {
    let resp = ask(rig.ws_port, &tv.token, body).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    resp.json()
}

async fn wall(rig: &Rig, tv: &Minted) -> Value {
    wall_with(rig, tv, &json!({})).await
}

/// Past the 500 ms the answer is cached for, so the next request is built anew.
async fn past_the_cache() {
    tokio::time::sleep(Duration::from_millis(650)).await;
}

/// Poll `waiter`'s wall until `done` holds (the primary's view has taken in what
/// the test fed it). Use a TV of its own: the TV under test keeps its budget and
/// its first answer.
async fn wall_until(
    rig: &Rig,
    waiter: &Minted,
    what: &str,
    done: impl Fn(&Value) -> bool,
) -> Value {
    wall_within(rig, waiter, what, READ_TIMEOUT, done).await
}

/// [`wall_until`] with the time it may take.
async fn wall_within(
    rig: &Rig,
    tv: &Minted,
    what: &str,
    limit: Duration,
    done: impl Fn(&Value) -> bool,
) -> Value {
    let start = Instant::now();
    loop {
        let body = wall(rig, tv).await;
        if done(&body) {
            return body;
        }
        assert!(
            start.elapsed() < limit,
            "timed out after {limit:?} waiting for {what}; the last wall was {body}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn column<'a>(body: &'a Value, host: &str) -> Option<&'a Value> {
    body["hosts"].as_array()?.iter().find(|h| h["host"] == host)
}

fn column_of<'a>(body: &'a Value, host: &str) -> &'a Value {
    column(body, host).unwrap_or_else(|| panic!("no column for {host}: {body}"))
}

/// The primary's column, and so its host label here.
fn primary(body: &Value) -> &Value {
    body["hosts"]
        .as_array()
        .and_then(|h| h.iter().find(|h| h["primary"] == true))
        .unwrap_or_else(|| panic!("no primary column: {body}"))
}

fn primary_label(body: &Value) -> String {
    primary(body)["host"]
        .as_str()
        .expect("a host label")
        .to_string()
}

/// Mother lists no job: `jobs` is absent or empty.
fn no_jobs(mother: &Value) -> bool {
    match mother.get("jobs") {
        None => true,
        Some(j) => j.as_array().is_some_and(Vec::is_empty),
    }
}

fn strip_clock(mut body: Value) -> Value {
    body.as_object_mut().unwrap().remove("as_of_ms");
    body
}

fn is_rev(s: &str) -> bool {
    s.len() == 16
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn sorted_keys(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v
        .as_object()
        .unwrap_or_else(|| panic!("not an object: {v}"))
        .keys()
        .cloned()
        .collect();
    k.sort();
    k
}

fn from_json(v: Value) -> ServerMsg {
    serde_json::from_value(v).expect("a ServerMsg")
}

/// The owner the fixtures' repository has: not a work owner, so a shared surface
/// may name the repository.
const PERSONAL_ORG: &str = "someone-personal";

/// A focus a personal satellite may publish (no label, summary or path: the
/// network filter admits nothing else from a host). `org` is the repository's
/// owner; a shared surface names the repository only for a personal one.
fn focus_owned_by(tag: &str, project: &str, org: Option<&str>) -> FocusMeta {
    serde_json::from_value(json!({
        "tag": tag, "agent_name": "cody", "display_name": "Cody in Somewhere Else",
        "project_name": project, "is_built_in": false, "org": org,
    }))
    .expect("a FocusMeta")
}

async fn publish_focus(sat: &mut RawSat, tag: &str, project: &str) {
    publish_focus_owned_by(sat, tag, project, Some(PERSONAL_ORG)).await;
}

async fn publish_focus_owned_by(sat: &mut RawSat, tag: &str, project: &str, org: Option<&str>) {
    let host = sat.name.clone();
    sat.publish(ServerMsg::FocusRegistryUpdated {
        focuses: vec![focus_owned_by(tag, project, org)],
        host: Some(host),
    })
    .await;
}

async fn publish_approval(sat: &mut RawSat, tag: &str, count: u32) {
    let host = sat.name.clone();
    sat.publish(ServerMsg::ApprovalPending {
        tag: tag.into(),
        count,
        host: Some(host),
        devices_may_answer: false,
        agent_class: None,
        repo: None,
        repo_owner: None,
    })
    .await;
}

/// A satellite `host-b` with one focus "A session in Project One" holding two
/// approvals and one job awaiting the operator. The waiter has seen all of it.
struct Estate {
    rig: Rig,
    sat: RawSat,
    waiter: Minted,
}

async fn estate() -> Estate {
    let rig = Rig::new().await;
    let waiter = new_tv(&rig, "Waiter");
    let mut sat = RawSat::connect(&rig, "host-b", Egress::Personal).await;
    publish_focus(&mut sat, "cody-1", "Project One").await;
    publish_approval(&mut sat, "cody-1", 2).await;
    sat.publish(from_json(json!({
        "type": "mother_jobs", "host": "host-b",
        "jobs": [{"id": "job-1", "state": "awaiting", "title": "Port the importer",
                  "activity": "gate_hold"}],
    })))
    .await;
    wall_until(&rig, &waiter, "the satellite's approval and job", |b| {
        column(b, "host-b").is_some_and(|c| c["counts"]["blocked"] == 1)
            && b["mother"]["awaiting"] == 1
    })
    .await;
    Estate { rig, sat, waiter }
}

// ── the wall's shape ──────────────────────────────────────────────────────────

// Bites: the route not served (404), any T5 field renamed or missing, or a key T5 does not
// list added to the answer.
#[tokio::test]
async fn an_apple_tv_gets_a_wall_with_exactly_the_t5_fields() {
    let rig = Rig::new().await;
    let tv = new_tv(&rig, "Living Room");
    let before = now_ms();
    let resp = ask(rig.ws_port, &tv.token, &json!({})).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let body = resp.json();
    assert_eq!(
        sorted_keys(&body),
        ["as_of_ms", "hosts", "mother", "privacy", "rev", "summary", "v"]
    );
    assert_eq!(body["v"], 1);
    assert!(is_rev(body["rev"].as_str().unwrap()), "{body}");
    let as_of = body["as_of_ms"].as_u64().expect("as_of_ms");
    assert!(as_of >= before && as_of <= now_ms() + 1_000, "{as_of}");
    assert_eq!(body["privacy"], false);
    assert_eq!(
        body["summary"],
        json!({"state": "green", "now": 0, "waiting": 0})
    );

    let hosts = body["hosts"].as_array().unwrap();
    assert_eq!(hosts.len(), 1, "a primary with no satellites: {body}");
    let p = &hosts[0];
    assert_eq!(p["primary"], true);
    assert_eq!(p["online"], true);
    assert_eq!(p["level"], "names");
    assert_eq!(p["dot"], "green");
    assert!(p["host"].as_str().is_some_and(|h| !h.is_empty()));
    assert_eq!(
        p["counts"],
        json!({"blocked": 0, "problem": 0, "waiting": 0, "working": 0, "idle": 0})
    );
    assert_eq!(p["tiles"], json!([]), "names: tiles are present, here none");
    assert_eq!(
        sorted_keys(p),
        ["counts", "dot", "host", "level", "online", "primary", "tiles"]
    );

    let mother = &body["mother"];
    assert_eq!(
        (&mother["running"], &mother["awaiting"], &mother["failed"]),
        (&json!(0), &json!(0), &json!(0))
    );
    for key in sorted_keys(mother) {
        assert!(
            ["running", "awaiting", "failed", "jobs"].contains(&key.as_str()),
            "mother has a key T5 does not name: {key}"
        );
    }
    assert!(body.get("unchanged").is_none());
}

// Bites: a wall answered with a cacheable, keep-alive or mis-sized response.
#[tokio::test]
async fn every_wall_answer_is_json_no_store_connection_close_with_the_length_it_says() {
    let rig = Rig::new().await;
    let tv = new_tv(&rig, "Living Room");
    let phone = rig.mint_device("iPhone");
    let requests: Vec<(&str, Vec<u8>, u16)> = vec![
        ("200", post(WALL, Some(&tv.token), "{}"), 200),
        ("401", post(WALL, Some("nobody"), "{}"), 401),
        ("403", post(WALL, Some(&phone.token), "{}"), 403),
        ("404", post("/v1/tv/wall/", Some(&tv.token), "{}"), 404),
        ("405", request_with("GET", WALL, &["Host: x"], ""), 405),
        ("400", post(WALL, Some(&tv.token), "[]"), 400),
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

// ── who is served ─────────────────────────────────────────────────────────────

// Bites: the kind test on the wall path removed or widened (a phone, an iPad, a watch, a
// satellite or an unknown kind reading the wall), or the refusal not `not_a_tv`.
#[tokio::test]
async fn any_token_but_an_apple_tvs_is_forbidden_not_a_tv_and_is_not_marked_seen() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    let ipad = of_kind(&rig, "iPad", DeviceKind::Ipad);
    let watch_token = mint_watch(&rig, "Watch");
    let sat = of_kind(&rig, "host-c", DeviceKind::Satellite);
    let future = of_kind(&rig, "Newer", DeviceKind::Unknown);
    for (what, token) in [
        ("phone", &phone.token),
        ("ipad", &ipad.token),
        ("watch", &watch_token.token),
        ("satellite", &sat.token),
        ("unknown kind", &future.token),
    ] {
        let resp = ask(rig.ws_port, token, &json!({})).await;
        assert_eq!(resp.status, 403, "{what}: {}", resp.text());
        assert_eq!(resp.json(), json!({"error": "not_a_tv"}), "{what}");
    }
    let (devices, hosts) = rig.registry.summaries(|_| false);
    assert!(
        devices
            .iter()
            .chain(hosts.iter())
            .all(|d| d.last_seen_at.is_none()),
        "a refused kind was marked seen"
    );
    // Control: the TV's own token is served by the same route.
    let tv = new_tv(&rig, "Living Room");
    assert_eq!(ask(rig.ws_port, &tv.token, &json!({})).await.status, 200);
}

// Bites: the wall served to a token nobody issued or to none (401 `unknown`).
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
        let resp = exchange(rig.ws_port, &request_with("POST", WALL, &lines, "{}")).await;
        assert_eq!(resp.status, 401, "{extra:?}: {}", resp.text());
        assert_eq!(resp.json(), json!({"error": "unknown"}), "{extra:?}");
    }
}

// Bites: a revoked TV still served, or its refusal reported as `unknown`.
#[tokio::test]
async fn a_revoked_tv_is_unauthorized_revoked_on_its_next_poll() {
    let rig = Rig::new().await;
    let tv = new_tv(&rig, "Living Room");
    assert_eq!(ask(rig.ws_port, &tv.token, &json!({})).await.status, 200);
    rig.registry
        .revoke(&tv.device_id, RevokedBy::Operator)
        .unwrap();
    let resp = ask(rig.ws_port, &tv.token, &json!({})).await;
    assert_eq!(resp.status, 401, "{}", resp.text());
    assert_eq!(resp.json(), json!({"error": "revoked"}));
}

// Bites: another method served, the Allow header missing, a query string taken as a
// credential or a route, a trailing slash served, an Origin accepted.
#[tokio::test]
async fn the_transport_rules_of_the_tv_routes_hold_for_the_wall() {
    let rig = Rig::new().await;
    let tv = new_tv(&rig, "Living Room");
    for method in ["GET", "PUT", "DELETE", "PATCH", "OPTIONS"] {
        let resp = exchange(rig.ws_port, &request_with(method, WALL, &["Host: x"], "")).await;
        assert_eq!(resp.status, 405, "{method}: {}", resp.text());
        assert_eq!(resp.header("Allow"), Some("POST"), "{method}");
        assert_eq!(resp.error(), "method_not_allowed", "{method}");
    }
    for path in [
        "/v1/tv/wall/",
        "/v1/tv/Wall",
        "/v1/tv/wall?x=1",
        &format!("/v1/tv/wall?token={}", tv.token),
    ] {
        let resp = exchange(rig.ws_port, &post(path, Some(&tv.token), "{}")).await;
        assert_eq!(resp.status, 404, "{path}: {}", resp.text());
        assert_eq!(resp.error(), "not_found");
    }
    let origin = request_with(
        "POST",
        WALL,
        &[
            "Host: 127.0.0.1",
            "Origin: http://evil.example",
            "Content-Type: application/json",
            "Content-Length: 2",
            &format!("Authorization: Bearer {}", tv.token),
        ],
        "{}",
    );
    let resp = exchange(rig.ws_port, &origin).await;
    assert_eq!(resp.status, 403, "{}", resp.text());
    assert_eq!(resp.error(), "origin");
    // None of that spent the TV's token.
    assert_eq!(ask(rig.ws_port, &tv.token, &json!({})).await.status, 200);
}

// Bites: a body that is not a JSON object served, or the wrong media type served.
#[tokio::test]
async fn a_body_that_is_not_json_is_415_and_not_an_object_is_a_bad_request() {
    let rig = Rig::new().await;
    let tv = new_tv(&rig, "Living Room");
    let auth = format!("Authorization: Bearer {}", tv.token);
    for content_type in [
        "Content-Type: text/plain",
        "Content-Type: application/jsonx",
    ] {
        let resp = exchange(
            rig.ws_port,
            &request_with(
                "POST",
                WALL,
                &["Host: x", content_type, "Content-Length: 2", &auth],
                "{}",
            ),
        )
        .await;
        assert_eq!(resp.status, 415, "{content_type}: {}", resp.text());
        assert_eq!(resp.error(), "unsupported_media_type");
    }
    for body in ["not json", "[]", "\"x\"", "42", "null", "{"] {
        let resp = exchange(rig.ws_port, &post(WALL, Some(&tv.token), body)).await;
        assert_eq!(resp.status, 400, "{body}: {}", resp.text());
        assert_eq!(resp.error(), "malformed");
    }
}

// Bites: a wall request opening a live connection for the TV (it is polled, not connected).
#[tokio::test]
async fn a_wall_request_does_not_connect_the_device() {
    let rig = Rig::new().await;
    let tv = new_tv(&rig, "Living Room");
    assert_eq!(ask(rig.ws_port, &tv.token, &json!({})).await.status, 200);
    assert!(!rig.hub.is_connected(&tv.device_id));
}

// ── the budget ────────────────────────────────────────────────────────────────

// Bites: a budget other than 90 a minute, one shared across TVs, or no Retry-After.
#[tokio::test]
async fn the_ninety_first_wall_request_in_a_minute_is_429_with_retry_after_and_per_tv() {
    let rig = Rig::new().await;
    let busy = new_tv(&rig, "Busy TV");
    let quiet = new_tv(&rig, "Quiet TV");
    for n in 1..=90 {
        let resp = ask(rig.ws_port, &busy.token, &json!({})).await;
        assert_eq!(resp.status, 200, "request {n}: {}", resp.text());
    }
    let resp = ask(rig.ws_port, &busy.token, &json!({})).await;
    assert_eq!(resp.status, 429, "{}", resp.text());
    assert_eq!(resp.error(), "rate_limited");
    let retry: u64 = resp
        .header("Retry-After")
        .expect("a Retry-After")
        .parse()
        .expect("whole seconds");
    assert!((1..=60).contains(&retry), "{retry}");
    assert_eq!(ask(rig.ws_port, &quiet.token, &json!({})).await.status, 200);
}

// Bites: the wall and unpair on separate budgets (T1: "wall + unpair 90 a minute per TV").
#[tokio::test]
async fn unpair_spends_the_same_budget_as_the_wall() {
    let rig = Rig::new().await;
    let tv = new_tv(&rig, "Living Room");
    for n in 1..=90 {
        let resp = ask(rig.ws_port, &tv.token, &json!({})).await;
        assert_eq!(resp.status, 200, "request {n}: {}", resp.text());
    }
    let resp = exchange(rig.ws_port, &post(UNPAIR, Some(&tv.token), "{}")).await;
    assert_eq!(resp.status, 429, "{}", resp.text());
    let (devices, _) = rig.registry.summaries(|_| false);
    assert!(
        devices
            .iter()
            .find(|d| d.id == tv.device_id)
            .is_some_and(|d| d.revoked_at.is_none()),
        "a refused unpair still unpaired the TV"
    );
}

// ── the cache and the profile ─────────────────────────────────────────────────

// Bites: no cache (two polls in one burst answered by two builds with two clocks), or a cache
// that outlives 500 ms.
#[tokio::test]
async fn the_answer_is_cached_half_a_second_per_tv_and_built_anew_after() {
    let rig = Rig::new().await;
    let tv = new_tv(&rig, "Living Room");
    let other = new_tv(&rig, "Other TV");
    let mut same = None;
    for _ in 0..5 {
        let start = Instant::now();
        let a = wall(&rig, &tv).await;
        let b = wall(&rig, &tv).await;
        if start.elapsed() < Duration::from_millis(400) {
            same = Some((a, b));
            break;
        }
        past_the_cache().await;
    }
    let (a, b) = same.expect("two polls within 400 ms");
    assert_eq!(a, b, "two polls inside 500 ms are the same answer");
    past_the_cache().await;
    let c = wall(&rig, &tv).await;
    assert!(
        c["as_of_ms"].as_u64() > a["as_of_ms"].as_u64(),
        "after 500 ms the wall is built again: {a} then {c}"
    );
    // The cache is the TV's own: another TV is answered for itself.
    let o = wall(&rig, &other).await;
    assert!(o["as_of_ms"].as_u64() >= a["as_of_ms"].as_u64());
}

// Bites: a profile change not reaching the TV's next poll (a cache that outlives its key, or a
// profile read once), or a restored default not coming back.
#[tokio::test]
async fn a_profile_change_reaches_the_next_poll_within_two_seconds() {
    let e = estate().await;
    let tv = new_tv(&e.rig, "Living Room");
    let first = wall(&e.rig, &tv).await;
    assert_eq!(column_of(&first, "host-b")["level"], "counts");

    let set = |p: TvProfile| {
        assert!(e.rig.registry.set_tv_profile(&tv.device_id, p).unwrap());
    };
    let mut p = TvProfile::default();
    p.hosts.insert("host-b".into(), Level::Names);
    set(p);
    let two = Duration::from_secs(2);
    let named = wall_within(&e.rig, &tv, "host-b to be named", two, |b| {
        column(b, "host-b").is_some_and(|c| c["level"] == "names")
    })
    .await;
    assert_eq!(
        column_of(&named, "host-b")["tiles"][0]["name"],
        "A session in Project One"
    );

    let mut p = TvProfile::default();
    p.hosts.insert("host-b".into(), Level::Hidden);
    set(p);
    let hidden = wall_within(&e.rig, &tv, "host-b to disappear", two, |b| {
        column(b, "host-b").is_none()
    })
    .await;
    assert_eq!(hidden["summary"]["state"], "green");
    assert_eq!(hidden["mother"]["awaiting"], 0);

    set(TvProfile::default());
    let back = wall_within(&e.rig, &tv, "the default to return", two, |b| {
        column(b, "host-b").is_some_and(|c| c["level"] == "counts")
    })
    .await;
    assert_eq!(back["summary"]["state"], "red");
}

// Bites: one TV's profile applied to another's answer.
#[tokio::test]
async fn each_tv_has_its_own_profile_and_its_own_ids() {
    let e = estate().await;
    e.rig.hub.set_tv_names_hosts(vec!["host-b".into()]);
    let a = new_tv(&e.rig, "TV One");
    let b = new_tv(&e.rig, "TV Two");
    let mut p = TvProfile::default();
    p.hosts.insert("host-b".into(), Level::Counts);
    assert!(e.rig.registry.set_tv_profile(&b.device_id, p).unwrap());

    let wa = wall(&e.rig, &a).await;
    let wb = wall(&e.rig, &b).await;
    assert_eq!(column_of(&wa, "host-b")["level"], "names");
    assert_eq!(column_of(&wb, "host-b")["level"], "counts");
    assert!(column_of(&wb, "host-b").get("tiles").is_none());

    // The same focus has an id per TV, and each TV's stays the same.
    let mut p = TvProfile::default();
    p.hosts.insert("host-b".into(), Level::Names);
    assert!(e.rig.registry.set_tv_profile(&b.device_id, p).unwrap());
    past_the_cache().await;
    let wa2 = wall(&e.rig, &a).await;
    let wb2 = wall(&e.rig, &b).await;
    let id = |w: &Value| {
        column_of(w, "host-b")["tiles"][0]["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(id(&wa), id(&wa2));
    assert_eq!(id(&wb2).len(), 16);
    assert_ne!(id(&wa), id(&wb2), "two TVs, two keys");
    assert!(!id(&wa).contains("cody-1"));
}

// ── what a host shows ─────────────────────────────────────────────────────────

// Bites: a satellite named by default (it must be counts), a host first seen after the TV
// paired given more than counts, or a Counts host naming a focus, project or job.
#[tokio::test]
async fn a_satellite_that_joins_after_the_tv_paired_is_a_counts_column_that_says_no_words() {
    let rig = Rig::new().await;
    let waiter = new_tv(&rig, "Waiter");
    let tv = new_tv(&rig, "Living Room");
    let first = wall(&rig, &tv).await;
    assert!(
        column(&first, "host-b").is_none(),
        "no satellite yet: {first}"
    );

    let mut sat = RawSat::connect(&rig, "host-b", Egress::Personal).await;
    publish_focus(&mut sat, "cody-1", "Project One").await;
    publish_approval(&mut sat, "cody-1", 2).await;
    sat.publish(from_json(json!({
        "type": "mother_jobs", "host": "host-b",
        "jobs": [{"id": "job-1", "state": "awaiting", "title": "Port the importer",
                  "activity": "gate_hold"}],
    })))
    .await;
    wall_until(&rig, &waiter, "host-b's approval and job", |b| {
        column(b, "host-b").is_some_and(|c| c["counts"]["blocked"] == 1)
            && b["mother"]["awaiting"] == 1
    })
    .await;
    past_the_cache().await;

    let resp = ask(rig.ws_port, &tv.token, &json!({})).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let body = resp.json();
    let b = column_of(&body, "host-b");
    assert_eq!(
        (&b["level"], &b["online"], &b["dot"]),
        (&json!("counts"), &json!(true), &json!("red"))
    );
    assert_eq!(b["counts"]["blocked"], 1);
    assert!(b.get("tiles").is_none() && b.get("more").is_none(), "{b}");
    assert_eq!(
        body["summary"],
        json!({"state": "red", "now": 1, "waiting": 1})
    );
    assert_eq!(body["mother"]["awaiting"], 1, "counted");
    assert!(
        no_jobs(&body["mother"]),
        "a Counts host's job is counted, not listed: {body}"
    );
    let text = resp.text();
    for word in ["cody-1", "Project One", "Port the importer", "job-1"] {
        assert!(!text.contains(word), "{word} reached a Counts host: {text}");
    }
    // The primary, which names by default, is not affected by a satellite's level.
    assert_eq!(primary(&body)["level"], "names");
}

// Bites: a shared surface naming the repository of a focus whose owner is a work owner or
// unknown (the name would leave the work org's boundary).
#[tokio::test]
async fn a_focus_owned_by_a_work_or_unknown_org_is_not_named_with_its_repository() {
    for org in [Some("carefeed"), Some("Carefeed"), None] {
        let rig = Rig::new().await;
        rig.hub.set_tv_names_hosts(vec!["host-b".into()]);
        let mut sat = RawSat::connect(&rig, "host-b", Egress::Personal).await;
        publish_focus_owned_by(&mut sat, "cody-1", "Project One", org).await;
        let tv = new_tv(&rig, "Living Room");
        let resp = ask(rig.ws_port, &tv.token, &json!({})).await;
        assert_eq!(resp.status, 200, "{}", resp.text());
        assert!(
            !resp.text().contains("Project One"),
            "{org:?}: the repository reached the TV: {}",
            resp.text()
        );
    }
}

// Bites: a shared surface listing a job whose pull request a work owner holds, or whose URL
// does not parse (the title would leave the work org's boundary).
#[tokio::test]
async fn a_job_with_a_work_owned_or_unparseable_pull_request_is_not_listed() {
    for url in ["https://github.com/carefeed/some-repo/pull/1", "not a url"] {
        let rig = Rig::new().await;
        rig.hub.set_tv_names_hosts(vec!["host-b".into()]);
        let mut sat = RawSat::connect(&rig, "host-b", Egress::Personal).await;
        sat.publish(from_json(json!({
            "type": "mother_jobs", "host": "host-b",
            "jobs": [{"id": "job-1", "state": "awaiting", "title": "Port the importer",
                      "pr_url": url, "activity": "gate_hold"}],
        })))
        .await;
        let tv = new_tv(&rig, "Living Room");
        let resp = ask(rig.ws_port, &tv.token, &json!({})).await;
        assert_eq!(resp.status, 200, "{}", resp.text());
        assert!(
            !resp.text().contains("Port the importer"),
            "{url}: the title reached the TV: {}",
            resp.text()
        );
    }
}

// Bites: names_hosts not read for the TV route, or a named host's tile and job not naming
// what the satellite said ("<Agent> in <Project>", the job's title) and nothing else.
#[tokio::test]
async fn a_satellite_in_names_hosts_is_named_with_tiles_and_jobs_and_nothing_more() {
    let e = estate().await;
    e.rig.hub.set_tv_names_hosts(vec!["host-b".into()]);
    let tv = new_tv(&e.rig, "Living Room");
    let resp = ask(e.rig.ws_port, &tv.token, &json!({})).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let body = resp.json();
    let b = column_of(&body, "host-b");
    assert_eq!(b["level"], "names");
    let tiles = b["tiles"].as_array().expect("tiles");
    assert_eq!(tiles.len(), 1, "{b}");
    let t = &tiles[0];
    assert_eq!(t["name"], "A session in Project One");
    assert_eq!(
        (&t["section"], &t["state"]),
        (&json!("now"), &json!("blocked"))
    );
    assert_eq!(
        t["waiting_items"],
        json!({"approvals": 2, "decisions": 0, "tracker": 0})
    );
    assert_eq!(t["focus_level"], "names");
    assert!(t.get("label").is_none() && t.get("summary").is_none() && t.get("since_ms").is_none());
    let id = t["id"].as_str().unwrap();
    assert_eq!(id.len(), 16);
    assert!(!id.contains("cody-1"));
    assert_eq!(
        sorted_keys(t),
        [
            "focus_level",
            "id",
            "name",
            "section",
            "state",
            "waiting_items"
        ]
    );

    let jobs = body["mother"]["jobs"]
        .as_array()
        .expect("jobs listed from a named host");
    assert_eq!(jobs.len(), 1, "{body}");
    assert_eq!(jobs[0]["host"], "host-b");
    assert_eq!(jobs[0]["state"], "awaiting");
    assert_eq!(jobs[0]["name"], "Port the importer");
    assert_ne!(jobs[0]["id"], "job-1");
    assert_eq!(jobs[0]["id"].as_str().unwrap().len(), 16);
    assert!(jobs[0].get("status_line").is_none());
    assert_eq!(body["summary"]["state"], "red");
    assert!(!resp.text().contains("cody-1"));
}

// Bites: a per-focus override not reaching the route (a Counts host that cannot name one
// focus), or the tag a TP3 override names being read as something else than host/tag.
#[tokio::test]
async fn a_focus_override_in_the_profile_names_one_focus_of_a_counts_host() {
    let e = estate().await;
    let tv = new_tv(&e.rig, "Living Room");
    let mut p = TvProfile::default();
    p.focuses.insert("host-b/cody-1".into(), Level::Names);
    assert!(e.rig.registry.set_tv_profile(&tv.device_id, p).unwrap());
    let body = wall(&e.rig, &tv).await;
    let b = column_of(&body, "host-b");
    assert_eq!(b["level"], "counts");
    assert_eq!(b["tiles"][0]["name"], "A session in Project One");
    assert_eq!(b["tiles"][0]["focus_level"], "names");
    assert_eq!(b["tiles"].as_array().unwrap().len(), 1);
    assert_eq!(b["counts"]["blocked"], 1);
}

// ── the TV may only ask for less ──────────────────────────────────────────────

async fn names_estate() -> (Estate, Minted) {
    let e = estate().await;
    e.rig.hub.set_tv_names_hosts(vec!["host-b".into()]);
    let tv = new_tv(&e.rig, "Living Room");
    (e, tv)
}

// Bites: any request key read as a level, a host, a profile or a widening (AC22): the answer
// to a raw client is its own profile's, whatever it sends.
#[tokio::test]
async fn a_raw_client_is_answered_its_own_profile_whatever_it_sends() {
    let (e, tv) = names_estate().await;
    let base = wall(&e.rig, &tv).await;
    assert_eq!(base["privacy"], false);
    assert_eq!(column_of(&base, "host-b")["level"], "names");
    assert!(column_of(&base, "host-b")["tiles"][0]
        .get("label")
        .is_none());
    let base = strip_clock(base);

    for body in [
        json!({"privacy": false}),
        json!({"privacy": false, "level": "details"}),
        json!({"level": "details", "host": "host-b", "tag": "cody-1"}),
        json!({"host": "host-c", "hosts": ["host-c"], "all": true}),
        json!({"profile": {"hosts": {"host-b": "details"}, "focuses": {"host-b/cody-1": "details"}}}),
        json!({"v": 2, "x": [1, 2, 3], "include_text": true, "fields": ["prompt", "command"]}),
        json!({"after": "garbage"}),
        json!({"after": 5}),
        json!({"after": ""}),
    ] {
        past_the_cache().await;
        let got = strip_clock(wall_with(&e.rig, &tv, &body).await);
        assert_eq!(got, base, "{body}");
    }
}

// Bites: privacy not lowering every host and focus (the primary and a named satellite keep
// their tiles), or only an exact `true` honoured (a client that fumbles the type must fail
// closed: less, never more).
#[tokio::test]
async fn privacy_true_or_anything_that_is_not_a_plain_false_lowers_every_host_to_counts() {
    let (e, tv) = names_estate().await;
    for privacy in [
        json!(true),
        json!("yes"),
        json!("true"),
        json!("false"),
        json!(1),
        json!(0),
        json!([]),
        json!({}),
    ] {
        past_the_cache().await;
        let body = wall_with(&e.rig, &tv, &json!({"privacy": privacy})).await;
        assert_eq!(body["privacy"], true, "privacy {privacy}: {body}");
        for h in body["hosts"].as_array().unwrap() {
            assert_eq!(h["level"], "counts", "privacy {privacy}: {h}");
            assert!(
                h.get("tiles").is_none() && h.get("more").is_none(),
                "privacy {privacy}: {h}"
            );
        }
        assert!(no_jobs(&body["mother"]), "privacy {privacy}: {body}");
        // The colour and the counts are still there: the TV hides words, not trouble.
        assert_eq!(body["summary"]["state"], "red", "privacy {privacy}");
        assert_eq!(column_of(&body, "host-b")["counts"]["blocked"], 1);
        assert_eq!(body["mother"]["awaiting"], 1);
    }
}

// Bites: the 500 ms cache keyed by the TV alone (an answer built for one `privacy` handed to a
// request that asked for the other), in either order, within one burst.
#[tokio::test]
async fn a_cached_answer_is_never_given_to_a_request_that_asked_for_something_else() {
    let (e, tv) = names_estate().await;
    for first_private in [true, false] {
        past_the_cache().await;
        let a = wall_with(&e.rig, &tv, &json!({"privacy": first_private})).await;
        let b = wall_with(&e.rig, &tv, &json!({"privacy": !first_private})).await;
        let c = wall_with(&e.rig, &tv, &json!({})).await;
        assert_eq!(a["privacy"], first_private);
        assert_eq!(b["privacy"], !first_private);
        assert_eq!(c["privacy"], false);
        let names = |w: &Value| column_of(w, "host-b").get("tiles").is_some();
        assert_eq!(names(&a), !first_private);
        assert_eq!(names(&b), first_private);
        assert!(names(&c));
    }
}

// ── after / unchanged ─────────────────────────────────────────────────────────

// Bites: `unchanged` not answered, answered with more than {v, rev, as_of_ms, unchanged}, or
// answered for a stale or garbage `after`.
#[tokio::test]
async fn after_the_current_rev_is_unchanged_and_any_other_after_is_the_whole_wall() {
    let (e, tv) = names_estate().await;
    let full = wall(&e.rig, &tv).await;
    let rev = full["rev"].as_str().unwrap().to_string();

    past_the_cache().await;
    let same = wall_with(&e.rig, &tv, &json!({"after": rev})).await;
    assert_eq!(sorted_keys(&same), ["as_of_ms", "rev", "unchanged", "v"]);
    assert_eq!(same["v"], 1);
    assert_eq!(same["rev"], full["rev"]);
    assert_eq!(same["unchanged"], true);
    assert!(same["as_of_ms"].as_u64().unwrap() >= full["as_of_ms"].as_u64().unwrap());

    for after in [
        json!("0000000000000000"),
        json!("garbage"),
        json!(""),
        json!(5),
        json!(["x"]),
    ] {
        past_the_cache().await;
        let got = wall_with(&e.rig, &tv, &json!({"after": after})).await;
        assert!(got.get("unchanged").is_none(), "{after}: {got}");
        assert_eq!(sorted_keys(&got), sorted_keys(&full), "{after}");
        assert_eq!(got["rev"], full["rev"], "{after}");
    }
    // `unchanged` comes from a cached answer too.
    let a = wall_with(&e.rig, &tv, &json!({"after": rev})).await;
    let b = wall_with(&e.rig, &tv, &json!({"after": rev})).await;
    assert_eq!(
        (&a["unchanged"], &b["unchanged"]),
        (&json!(true), &json!(true))
    );
}

// Bites: the rev not following the view (a TV that never refreshes), or following the clock
// (a TV that never hears "unchanged").
#[tokio::test]
async fn a_change_in_the_view_makes_a_new_rev_and_a_quiet_wall_keeps_its_rev() {
    let (mut e, tv) = names_estate().await;
    let before = wall(&e.rig, &tv).await;
    past_the_cache().await;
    let quiet = wall(&e.rig, &tv).await;
    assert_eq!(quiet["rev"], before["rev"]);
    assert_ne!(
        quiet["as_of_ms"], before["as_of_ms"],
        "the clock moved, the rev did not"
    );

    publish_approval(&mut e.sat, "cody-1", 0).await;
    wall_until(&e.rig, &e.waiter, "the approval to clear", |b| {
        column(b, "host-b").is_some_and(|c| c["counts"]["blocked"] == 0)
    })
    .await;
    past_the_cache().await;
    // The TV's own old rev is told the whole new wall.
    let after = wall_with(&e.rig, &tv, &json!({"after": before["rev"]})).await;
    assert!(after.get("unchanged").is_none(), "{after}");
    assert_ne!(after["rev"], before["rev"]);
    assert_eq!(column_of(&after, "host-b")["counts"]["blocked"], 0);
    assert_eq!(
        after["summary"]["state"], "amber",
        "the job still waits: {after}"
    );
    // And the new rev is then unchanged.
    let again = wall_with(&e.rig, &tv, &json!({"after": after["rev"]})).await;
    assert_eq!(again["unchanged"], true);
}

// Bites: `after` from a wall built without privacy answered `unchanged` to a request that asks
// for privacy (the TV would keep showing names).
#[tokio::test]
async fn an_after_from_one_privacy_is_not_unchanged_for_the_other() {
    let (e, tv) = names_estate().await;
    let open = wall(&e.rig, &tv).await;
    past_the_cache().await;
    let private = wall_with(&e.rig, &tv, &json!({"after": open["rev"], "privacy": true})).await;
    assert!(private.get("unchanged").is_none(), "{private}");
    assert_eq!(private["privacy"], true);
    assert_ne!(private["rev"], open["rev"]);
}

// ── offline satellites ────────────────────────────────────────────────────────

// Bites: a registered satellite that never connected left out of the wall, shown online, or
// counted.
#[tokio::test]
async fn a_registered_satellite_that_is_not_connected_is_an_offline_grey_column() {
    let rig = Rig::new().await;
    let _ = of_kind(&rig, "host-c", DeviceKind::Satellite);
    let tv = new_tv(&rig, "Living Room");
    let body = wall(&rig, &tv).await;
    let c = column_of(&body, "host-c");
    assert_eq!((&c["online"], &c["dot"]), (&json!(false), &json!("grey")));
    assert_eq!(
        c["counts"],
        json!({"blocked": 0, "problem": 0, "waiting": 0, "working": 0, "idle": 0})
    );
    assert!(c.get("tiles").is_none() && c.get("more").is_none());
    assert_eq!(
        body["summary"]["state"], "green",
        "an offline host never gives the summary a colour"
    );
    assert_eq!(primary(&body)["dot"], "green");
    assert_eq!(body["hosts"][0]["primary"], true);
}

// Bites: a satellite that went away keeping its last red or amber state in the counts or the
// summary (T6: an offline satellite's last-known state never counts), or its words.
#[tokio::test]
async fn a_satellite_that_goes_away_keeps_its_column_but_its_last_state_counts_for_nothing() {
    let e = estate().await;
    let Estate { rig, sat, waiter } = e;
    rig.hub.set_tv_names_hosts(vec!["host-b".into()]);
    let tv = new_tv(&rig, "Living Room");
    // Control: while it is up, it is named, red, and in the summary.
    let up = wall(&rig, &tv).await;
    assert_eq!(column_of(&up, "host-b")["dot"], "red");
    assert_eq!(up["summary"]["state"], "red");
    assert!(up.to_string().contains("Project One"));

    drop(sat);
    let gone = "host-b".to_string();
    Rig::wait_until("the satellite to be gone", || {
        !rig.hub.router().is_connected(&gone)
    })
    .await;
    let down = wall_until(&rig, &waiter, "host-b to be offline", |b| {
        column(b, "host-b").is_some_and(|c| c["online"] == false)
    })
    .await;
    assert_eq!(column_of(&down, "host-b")["dot"], "grey");
    assert_eq!(
        down["summary"],
        json!({"state": "green", "now": 0, "waiting": 0})
    );
    assert_eq!(down["mother"]["awaiting"], 0);

    past_the_cache().await;
    let resp = ask(rig.ws_port, &tv.token, &json!({})).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let text = resp.text();
    let body = resp.json();
    let b = column_of(&body, "host-b");
    assert_eq!(b["online"], false);
    assert_eq!(b["dot"], "grey");
    assert_eq!(b["counts"]["blocked"], 0);
    assert!(b.get("tiles").is_none());
    if let Some(since) = b.get("offline_since_ms") {
        assert!(since.as_u64().unwrap() <= now_ms() + 1_000, "{b}");
    }
    assert!(
        !text.contains("Project One") && !text.contains("Port the importer"),
        "{text}"
    );
}

// ── never sent ────────────────────────────────────────────────────────────────

const M_DECISION: &str = "MARK-DECISION-PROMPT-91c2";
const M_OPTION: &str = "MARK-DECISION-OPTION-4d7e";
const M_QUESTION: &str = "MARK-JOB-QUESTION-5a60";
const M_FAILURE: &str = "MARK-JOB-FAILURE-b813";
const M_PLAN: &str = "MARK-JOB-PLAN-27ee";
const M_NOTES: &str = "MARK-JOB-NOTES-0f35";
// A pull-request URL a personal owner holds (a shared surface withholds a job whose URL is
// a work owner's or does not parse), carrying the marker in its repository segment.
const M_PRURL_MARK: &str = "MARK-JOB-PRURL-c9a4";
const M_PRURL: &str = "https://github.com/someone-personal/MARK-JOB-PRURL-c9a4/pull/1";
const M_PATH: &str = "MARK-FOCUS-PATH-68b1";
const M_LABEL: &str = "MARK-FOCUS-LABEL-d3f0";
const M_SUMMARY: &str = "MARK-FOCUS-SUMMARY-7712";
const M_COMMAND: &str = "MARK-APPROVAL-COMMAND-a5e9";
const MARKERS: &[&str] = &[
    M_DECISION,
    M_OPTION,
    M_QUESTION,
    M_FAILURE,
    M_PLAN,
    M_NOTES,
    M_PRURL,
    M_PRURL_MARK,
    M_PATH,
    M_COMMAND,
];

/// What a personal satellite and the primary itself feed a view with, every
/// free-text field carrying a marker, and the satellite's approval and held job
/// the waiter waits on.
async fn seeded() -> (Rig, RawSat, PrimaryState, Minted) {
    let rig = Rig::new().await;
    let waiter = new_tv(&rig, "Waiter");
    let mut sat = RawSat::connect(&rig, "host-b", Egress::Personal).await;
    publish_focus(&mut sat, "cody-1", "Project One").await;
    publish_approval(&mut sat, "cody-1", 2).await;
    sat.publish(from_json(json!({
        "type": "decision_request", "tag": "cody-1", "request_id": "req-open", "host": "host-b",
        "prompt": M_DECISION, "detail": M_DECISION, "agent_class": "perri",
        "choices": [{"id": "a", "label": M_OPTION, "is_default": true},
                    {"id": "b", "label": M_OPTION, "is_default": false}],
    })))
    .await;
    sat.publish(from_json(json!({
        "type": "mother_jobs", "host": "host-b",
        "jobs": [{"id": "job-1", "state": "awaiting", "title": "Port the importer",
                  "question": M_QUESTION, "plan_path": format!("/tmp/x/{M_PLAN}"),
                  "adherence_notes": M_NOTES, "pr_url": M_PRURL, "actual_cost_usd": 7.31994137,
                  "paused_reason": "user", "activity": "gate_hold"},
                 {"id": "job-2", "state": "failed", "title": "Port the exporter",
                  "finished_at": chrono::Utc::now().to_rfc3339(),
                  "question": M_QUESTION}],
    })))
    .await;

    // The primary's own: a focus with a label and a path, a held approval whose
    // command carries a marker, and a job.
    let own_path = format!("/tmp/x/{M_PATH}");
    rig.session_mgr
        .lock()
        .unwrap()
        .set_focus_registry(vec![focus("own-1", Some(M_LABEL), Some(own_path.as_str()))]);
    let primary = PrimaryState::wire(&rig);
    primary.hold("own-1", &format!("echo {M_COMMAND}")).await;
    primary.publish_jobs(
        &rig,
        vec![serde_json::from_value(json!({
            "id": "own-job", "state": "awaiting", "title": "Own job", "activity": "gate_hold",
            "question": M_QUESTION, "plan_path": format!("/tmp/x/{M_PLAN}"),
            "failure_reason": M_FAILURE,
        }))
        .unwrap()],
    );
    wall_until(
        &rig,
        &waiter,
        "the satellite's and the primary's jobs",
        |b| {
            column(b, "host-b").is_some_and(|c| c["counts"]["blocked"] == 1)
                && b["mother"]["awaiting"].as_u64() >= Some(2)
        },
    )
    .await;
    (rig, sat, primary, waiter)
}

// Bites: any prompt, option, question, failure reason, plan path, note, PR url, cost, path or
// command copied into the answer at any level (AC9, AC18), checked against what the real view
// delivered: the control reads the same markers in a phone's own replay.
#[tokio::test]
async fn no_word_the_wall_may_not_send_reaches_the_tv_at_any_level_through_the_real_view() {
    let (rig, _sat, _primary, waiter) = seeded().await;
    // Control: the view the primary builds really does carry the job's words.
    let phone = rig.mint_device("iPhone");
    let replay = serde_json::to_string(&phone_connect_replay(&rig, &phone.token).await).unwrap();
    assert!(
        replay.contains(M_QUESTION),
        "control: the view carries the question: {replay}"
    );

    let probe = wall(&rig, &waiter).await;
    let own = primary_label(&probe);
    let tv = new_tv(&rig, "Living Room");
    for level in [Level::Counts, Level::Names, Level::Details] {
        let mut p = TvProfile::default();
        p.hosts.insert(own.clone(), level);
        p.hosts.insert("host-b".into(), level);
        assert!(rig.registry.set_tv_profile(&tv.device_id, p).unwrap());
        past_the_cache().await;
        let resp = ask(rig.ws_port, &tv.token, &json!({})).await;
        assert_eq!(resp.status, 200, "{}", resp.text());
        let text = resp.text();
        for m in MARKERS {
            assert!(!text.contains(m), "{level:?}: {m} reached the TV: {text}");
        }
        for never in [
            "7.31994137",
            "/tmp/x",
            "req-open",
            "own-1",
            "cody-1",
            "job-1",
            "job-2",
            "own-job",
        ] {
            assert!(
                !text.contains(never),
                "{level:?}: {never} reached the TV: {text}"
            );
        }
        for key in [
            "\"prompt\"",
            "\"choices\"",
            "\"question\"",
            "\"failure_reason\"",
            "\"plan_path\"",
            "\"command\"",
            "\"project_path\"",
            "\"actual_cost_usd\"",
            "\"pr_url\"",
        ] {
            assert!(
                !text.contains(key),
                "{level:?}: the key {key} reached the TV: {text}"
            );
        }
        let body = resp.json();
        // The words it may send are there at Names and up, and a focus's label or
        // summary only at Details.
        assert_eq!(column_of(&body, "host-b")["level"], level_name(level));
        if level != Level::Counts {
            assert!(
                text.contains("A session in Project One"),
                "{level:?}: {text}"
            );
            assert!(text.contains("Port the importer"), "{level:?}: {text}");
        }
        if level != Level::Details {
            for word in [M_LABEL, M_SUMMARY] {
                assert!(
                    !text.contains(word),
                    "{level:?}: {word} below Details: {text}"
                );
            }
        }
    }
}

fn level_name(level: Level) -> &'static str {
    match level {
        Level::Hidden => "hidden",
        Level::Counts => "counts",
        Level::Names => "names",
        Level::Details => "details",
    }
}

// Bites: the work-send job (or any Mother job's raw id) counted or named once it is in the
// view the TV is served from.
#[tokio::test]
async fn a_work_send_job_in_the_view_is_neither_counted_nor_named() {
    let rig = Rig::new().await;
    let waiter = new_tv(&rig, "Waiter");
    // A personal satellite never publishes a work-send job (the primary drops the
    // frame), so the one that can reach the view is the primary's own.
    let primary = PrimaryState::wire(&rig);
    primary.publish_jobs(
        &rig,
        vec![
            serde_json::from_value(json!({
                "id": "job-keep", "state": "awaiting", "title": "Kept job", "activity": "gate_hold",
            }))
            .unwrap(),
            serde_json::from_value(json!({
                "id": "job-work", "state": "awaiting", "title": "MARK-WORK-ITEM-TITLE",
                "activity": "gate_hold",
                "origin": {"label": nostromo::mother::WORK_SEND_JOB_LABEL},
            }))
            .unwrap(),
        ],
    );
    let probe = wall_until(&rig, &waiter, "the jobs", |b| {
        b["mother"]["awaiting"].as_u64() >= Some(1)
    })
    .await;
    let own = primary_label(&probe);
    let tv = new_tv(&rig, "Living Room");
    let mut p = TvProfile::default();
    p.hosts.insert(own, Level::Details);
    assert!(rig.registry.set_tv_profile(&tv.device_id, p).unwrap());
    let resp = ask(rig.ws_port, &tv.token, &json!({})).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let body = resp.json();
    assert_eq!(body["mother"]["awaiting"], 1, "{body}");
    assert!(!resp.text().contains("MARK-WORK-ITEM-TITLE"));
    let jobs = body["mother"]["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["name"], "Kept job");
}
