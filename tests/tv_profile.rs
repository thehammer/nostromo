//! Setting what an Apple TV shows, end to end (TP3, `docs/device-tv.md` T5, T6
//! and T7): the local admin verbs `DeviceTvSetLevel` and `DeviceTvProfile`, and
//! what the TV's next `POST /v1/tv/wall` shows once they have run.
//!
//! Real daemon front end (`tests/support/ws_rig.rs`), a tempdir registry, a
//! local admin client on the Unix socket (the CLI or the Mac app), paired TVs
//! minted in the registry, real satellites in it. How a TV is paired is
//! `tests/tv_pairing.rs`; what the wall shows at a level is `tests/tv_wall.rs`.
//!
//! What these pin, from outside: a level set for a host or a focus reaches the
//! very next poll (within two seconds, no waiting out the 500 ms cache); Hidden
//! removes a host from every byte of the answer; a focus override lifts or
//! lowers one focus and clearing it restores; `default` restores T6's default;
//! only a local admin client on the primary may use either verb (never a phone,
//! a satellite's uplink, or a TV, whatever a TV puts in a request body); bad
//! input and the wrong device are refused and change nothing; the profile
//! survives a restart and an older record reads as defaults; and the reply is
//! the bytes the tvOS and Mac apps decode.
//!
//! Every test carries a `// Bites:` line: the change to the daemon that would
//! make it fail. Placeholders only: hosts `host-a`, `host-b`, `host-c`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use futures::{SinkExt, StreamExt};
use nostromo::ipc::devices::{
    DeviceKind, DeviceRegistry, Egress, Level, RevokedBy, SatelliteAdmin, TvProfile,
};
use nostromo::ipc::peer::{is_refusal, kind_allows};
use nostromo::ipc::protocol::{
    ClientMsg, FocusMeta, ServerMsg, Topic, TvFocusLevel, TvHostLevel, PROTOCOL_VERSION,
};
use nostromo::ipc::uplink_wire::UplinkFrame;
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;
#[path = "support/watch_rig.rs"]
mod watch;
use watch::*;

const WALL: &str = "/v1/tv/wall";
const PAIR_POLL: &str = "/v1/tv/pair/poll";

/// The label a focus on the primary carries; it reaches the wall only at Details.
const LABEL: &str = "Label Alpha";
const PERSONAL_ORG: &str = "someone-personal";

// ── set-up (copied from tests/tv_wall.rs) ─────────────────────────────────────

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

async fn wall(rig: &Rig, tv: &Minted) -> Value {
    wall_text(rig, tv).await.0
}

/// The wall, and every byte of the response it came in.
async fn wall_text(rig: &Rig, tv: &Minted) -> (Value, String) {
    let resp = ask(rig.ws_port, &tv.token, &json!({})).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    (resp.json(), resp.text())
}

async fn wall_until(
    rig: &Rig,
    waiter: &Minted,
    what: &str,
    done: impl Fn(&Value) -> bool,
) -> Value {
    let start = Instant::now();
    loop {
        let body = wall(rig, waiter).await;
        if done(&body) {
            return body;
        }
        assert!(
            start.elapsed() < READ_TIMEOUT,
            "timed out waiting for {what}; the last wall was {body}"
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

fn has_primary_column(body: &Value) -> bool {
    body["hosts"]
        .as_array()
        .is_some_and(|h| h.iter().any(|c| c["primary"] == true))
}

fn primary_label(body: &Value) -> String {
    body["hosts"]
        .as_array()
        .and_then(|h| h.iter().find(|h| h["primary"] == true))
        .unwrap_or_else(|| panic!("no primary column: {body}"))["host"]
        .as_str()
        .expect("a host label")
        .to_string()
}

fn tile_names(body: &Value, host: &str) -> Vec<String> {
    let mut names: Vec<String> = column(body, host)
        .and_then(|c| c["tiles"].as_array())
        .map(|t| {
            t.iter()
                .filter_map(|x| x["name"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn focus_owned_by(tag: &str, project: &str) -> FocusMeta {
    serde_json::from_value(json!({
        "tag": tag, "agent_name": "cody", "display_name": "Cody in Somewhere Else",
        "project_name": project, "is_built_in": false, "org": PERSONAL_ORG,
    }))
    .expect("a FocusMeta")
}

/// A primary focus whose project name the wall may show, so Details may show its label.
fn own_focus(tag: &str, label: &str, project: &str) -> FocusMeta {
    serde_json::from_value(json!({
        "tag": tag, "agent_name": "cody", "display_name": format!("agent for {tag}"),
        "label": label, "project_name": project, "project_path": "/tmp/x/MARK-PATH",
        "is_built_in": false, "org": PERSONAL_ORG,
    }))
    .expect("a FocusMeta")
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

fn from_json(v: Value) -> ServerMsg {
    serde_json::from_value(v).expect("a ServerMsg")
}

/// A satellite `host-b` with one focus "A session in Project One" holding two
/// approvals and one job awaiting the operator; the waiter has seen all of it.
struct Estate {
    rig: Rig,
    #[allow(dead_code)]
    sat: RawSat,
}

async fn estate() -> Estate {
    let rig = Rig::new().await;
    let waiter = new_tv(&rig, "Waiter");
    let mut sat = RawSat::connect(&rig, "host-b", Egress::Personal).await;
    let host = sat.name.clone();
    sat.publish(ServerMsg::FocusRegistryUpdated {
        focuses: vec![focus_owned_by("cody-1", "Project One")],
        host: Some(host),
    })
    .await;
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
    Estate { rig, sat }
}

/// A satellite `host-b` named on the TV wall by default, with two focuses each
/// holding one approval.
async fn two_focus_estate() -> Estate {
    let rig = Rig::new().await;
    rig.hub.set_tv_names_hosts(vec!["host-b".into()]);
    let waiter = new_tv(&rig, "Waiter");
    let mut sat = RawSat::connect(&rig, "host-b", Egress::Personal).await;
    let host = sat.name.clone();
    sat.publish(ServerMsg::FocusRegistryUpdated {
        focuses: vec![
            focus_owned_by("cody-1", "Project One"),
            focus_owned_by("cody-2", "Project Two"),
        ],
        host: Some(host),
    })
    .await;
    publish_approval(&mut sat, "cody-1", 1).await;
    publish_approval(&mut sat, "cody-2", 1).await;
    wall_until(&rig, &waiter, "both approvals", |b| {
        column(b, "host-b").is_some_and(|c| c["counts"]["blocked"] == 2)
    })
    .await;
    Estate { rig, sat }
}

/// The primary holds one labelled focus with a held approval; returns the
/// primary's host label.
async fn primary_estate() -> (Rig, PrimaryState, String) {
    let rig = Rig::new().await;
    let waiter = new_tv(&rig, "Waiter");
    rig.session_mgr
        .lock()
        .unwrap()
        .set_focus_registry(vec![own_focus("own-1", LABEL, "Project Zero")]);
    let primary = PrimaryState::wire(&rig);
    primary.hold("own-1", "echo hello").await;
    let probe = wall_until(&rig, &waiter, "the primary's held approval", |b| {
        b["hosts"].as_array().is_some_and(|h| {
            h.iter()
                .any(|c| c["primary"] == true && c["counts"]["blocked"] == 1)
        })
    })
    .await;
    let own = primary_label(&probe);
    (rig, primary, own)
}

async fn own_label(rig: &Rig) -> String {
    let probe = new_tv(rig, "Probe TV");
    primary_label(&wall(rig, &probe).await)
}

// ── the admin client ──────────────────────────────────────────────────────────

/// A local admin connection (the CLI or the Mac app).
async fn admin(rig: &Rig) -> Conn {
    rig.unix(vec![Topic::Devices], false).await
}

#[derive(Debug)]
enum Reply {
    Profile {
        device: String,
        hosts: Vec<TvHostLevel>,
        focuses: Vec<TvFocusLevel>,
        /// The frame exactly as the daemon sent it.
        raw: String,
    },
    Refused(String),
}

impl Reply {
    fn profile(self) -> (Vec<TvHostLevel>, Vec<TvFocusLevel>) {
        match self {
            Reply::Profile { hosts, focuses, .. } => (hosts, focuses),
            Reply::Refused(r) => panic!("expected a profile, was refused: {r}"),
        }
    }

    fn refusal(self) -> String {
        match self {
            Reply::Refused(r) => r,
            Reply::Profile { hosts, focuses, .. } => {
                panic!("expected a refusal, got a profile: {hosts:?} {focuses:?}")
            }
        }
    }
}

fn set_msg(
    rid: &str,
    device: &str,
    host: &str,
    tag: Option<&str>,
    level: Option<Level>,
) -> ClientMsg {
    ClientMsg::DeviceTvSetLevel {
        request_id: rid.into(),
        device: device.into(),
        host: host.into(),
        tag: tag.map(str::to_string),
        level,
    }
}

fn profile_msg(rid: &str, device: &str) -> ClientMsg {
    ClientMsg::DeviceTvProfile {
        request_id: rid.into(),
        device: device.into(),
    }
}

async fn send_verb(conn: &mut Conn, rid: &str, msg: ClientMsg) -> Reply {
    conn.send(&msg).await;
    let reply = conn
        .next_matching("the answer to the verb", |m| match m {
            ServerMsg::DeviceTvProfileResp { request_id, .. }
            | ServerMsg::DeviceAdminError { request_id, .. } => request_id == rid,
            _ => false,
        })
        .await;
    match reply {
        ServerMsg::DeviceTvProfileResp {
            device,
            hosts,
            focuses,
            ..
        } => {
            let raw = conn
                .raw
                .iter()
                .rev()
                .find(|r| {
                    serde_json::from_str::<Value>(r)
                        .is_ok_and(|v| v["request_id"] == json!(rid) && v["hosts"].is_array())
                })
                .cloned()
                .expect("the raw frame");
            Reply::Profile {
                device,
                hosts,
                focuses,
                raw,
            }
        }
        ServerMsg::DeviceAdminError { reason, .. } => Reply::Refused(reason),
        _ => unreachable!(),
    }
}

async fn set_level(
    conn: &mut Conn,
    device: &str,
    host: &str,
    tag: Option<&str>,
    level: Option<Level>,
) -> Reply {
    let rid = request_id();
    send_verb(conn, &rid, set_msg(&rid, device, host, tag, level)).await
}

async fn profile_of(conn: &mut Conn, device: &str) -> (Vec<TvHostLevel>, Vec<TvFocusLevel>) {
    let rid = request_id();
    send_verb(conn, &rid, profile_msg(&rid, device))
        .await
        .profile()
}

fn host_entry<'a>(hosts: &'a [TvHostLevel], host: &str) -> &'a TvHostLevel {
    hosts
        .iter()
        .find(|h| h.host == host)
        .unwrap_or_else(|| panic!("{host} is not listed: {hosts:?}"))
}

fn focus_entry(host: &str, tag: &str, level: Level) -> TvFocusLevel {
    TvFocusLevel {
        host: host.into(),
        tag: tag.into(),
        level,
    }
}

/// What the registry holds for this TV.
fn stored(rig: &Rig, tv: &Minted) -> TvProfile {
    rig.registry
        .tv_wall_key(&tv.device_id)
        .expect("an active TV")
        .profile
}

/// A non-trivial profile written straight to the registry (set-up for the
/// refusal tests: it must survive them).
fn seed_profile(rig: &Rig, tv: &Minted) -> TvProfile {
    let mut p = TvProfile::default();
    p.hosts.insert("host-b".into(), Level::Details);
    p.focuses.insert("host-b/cody-1".into(), Level::Names);
    assert!(rig
        .registry
        .set_tv_profile(&tv.device_id, p.clone())
        .unwrap());
    p
}

fn tag_of_profile_resp() -> String {
    serde_json::to_value(ServerMsg::DeviceTvProfileResp {
        request_id: String::new(),
        device: String::new(),
        hosts: vec![],
        focuses: vec![],
    })
    .unwrap()["type"]
        .as_str()
        .unwrap()
        .to_string()
}

// ═════════════════════════════════════════════════════════════════════════════
// T7: a level set reaches the next poll
// ═════════════════════════════════════════════════════════════════════════════

// Bites: a setter that does not invalidate the TV's 500 ms wall cache (the poll straight after
// the change shows the old level), or that is slow; Details not adding the focus's label;
// Counts leaving a name or a label behind.
#[tokio::test]
async fn raising_a_host_to_details_shows_its_labels_and_lowering_to_counts_removes_every_name_on_the_very_next_poll(
) {
    let (rig, _primary, own) = primary_estate().await;
    let mut admin = admin(&rig).await;
    let tv = new_tv(&rig, "Living Room");

    let (base, base_text) = wall_text(&rig, &tv).await;
    assert_eq!(column_of(&base, &own)["level"], "names");
    let names = tile_names(&base, &own);
    assert_eq!(names.len(), 1, "{base}");
    assert!(!base_text.contains(LABEL), "a label at Names: {base_text}");

    // No sleep between the baseline poll and the change: the answer is cached.
    let start = Instant::now();
    let (hosts, _) = set_level(&mut admin, &tv.device_id, &own, None, Some(Level::Details))
        .await
        .profile();
    let entry = host_entry(&hosts, &own);
    assert_eq!((entry.level, entry.default), (Level::Details, false));
    let (body, text) = wall_text(&rig, &tv).await;
    assert_eq!(column_of(&body, &own)["level"], "details", "{body}");
    assert!(text.contains(LABEL), "Details shows the label: {text}");
    assert_eq!(column_of(&body, &own)["tiles"][0]["focus_level"], "details");

    let (hosts, _) = set_level(&mut admin, &tv.device_id, &own, None, Some(Level::Counts))
        .await
        .profile();
    assert_eq!(host_entry(&hosts, &own).level, Level::Counts);
    let (body, text) = wall_text(&rig, &tv).await;
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "set and poll took {:?}",
        start.elapsed()
    );
    let c = column_of(&body, &own);
    assert_eq!(c["level"], "counts", "{body}");
    assert!(c.get("tiles").is_none() && c.get("more").is_none(), "{c}");
    assert_eq!(c["counts"]["blocked"], 1, "the count stays: {c}");
    assert!(!text.contains(LABEL), "the label stayed: {text}");
    for name in &names {
        assert!(!text.contains(name.as_str()), "{name} stayed: {text}");
    }
}

// Bites: Hidden leaving the host's column, its effect on the summary or the Mother counts, or
// any string of it (label, project name, job title) in the response; a hidden host dropping
// out of the profile reply; Hidden not applying to the primary.
#[tokio::test]
async fn hiding_a_host_removes_its_column_its_effect_on_the_summary_and_every_string_of_it() {
    let e = estate().await;
    let rig = &e.rig;
    rig.hub.set_tv_names_hosts(vec!["host-b".into()]);
    let mut admin = admin(rig).await;
    let tv = new_tv(rig, "Living Room");

    let (before, before_text) = wall_text(rig, &tv).await;
    assert_eq!(before["summary"]["state"], "red", "{before}");
    for word in ["host-b", "Project One", "Port the importer"] {
        assert!(before_text.contains(word), "control: {word}: {before_text}");
    }

    let (hosts, _) = set_level(
        &mut admin,
        &tv.device_id,
        "host-b",
        None,
        Some(Level::Hidden),
    )
    .await
    .profile();
    let entry = host_entry(&hosts, "host-b");
    assert_eq!(
        (entry.level, entry.default),
        (Level::Hidden, false),
        "a hidden host is still listed to the admin"
    );
    let (body, text) = wall_text(rig, &tv).await;
    assert!(column(&body, "host-b").is_none(), "{body}");
    assert_eq!(
        body["summary"],
        json!({"state": "green", "now": 0, "waiting": 0}),
        "{body}"
    );
    assert_eq!(body["mother"]["awaiting"], 0, "{body}");
    for word in [
        "host-b",
        "Project One",
        "Port the importer",
        "cody-1",
        "job-1",
    ] {
        assert!(
            !text.contains(word),
            "{word} reached a hidden host's TV: {text}"
        );
    }

    // The primary can be hidden too.
    assert!(has_primary_column(&body));
    let own = primary_label(&body);
    set_level(&mut admin, &tv.device_id, &own, None, Some(Level::Hidden))
        .await
        .profile();
    let (body, text) = wall_text(rig, &tv).await;
    assert!(!has_primary_column(&body), "{body}");
    assert!(!text.contains(&format!("\"{own}\"")), "{text}");
}

// Bites: a focus override not applied (or only upward), an override that leaks a name through
// a Counts focus, or clearing that does not restore the host's level.
#[tokio::test]
async fn a_focus_override_raises_one_focus_lowers_another_and_clearing_restores() {
    let e = two_focus_estate().await;
    let rig = &e.rig;
    let mut admin = admin(rig).await;
    let tv = new_tv(rig, "Living Room");
    let one = "A session in Project One".to_string();
    let two = "A session in Project Two".to_string();

    let base = wall(rig, &tv).await;
    assert_eq!(column_of(&base, "host-b")["level"], "names");
    assert_eq!(tile_names(&base, "host-b"), [one.clone(), two.clone()]);

    // Raise one focus to Details on the Names host.
    let (hosts, focuses) = set_level(
        &mut admin,
        &tv.device_id,
        "host-b",
        Some("cody-1"),
        Some(Level::Details),
    )
    .await
    .profile();
    assert_eq!(focuses, [focus_entry("host-b", "cody-1", Level::Details)]);
    let entry = host_entry(&hosts, "host-b");
    assert_eq!((entry.level, entry.default), (Level::Names, true));
    let body = wall(rig, &tv).await;
    let tiles = column_of(&body, "host-b")["tiles"]
        .as_array()
        .unwrap()
        .clone();
    let tile = |name: &str| tiles.iter().find(|t| t["name"] == name).cloned();
    assert_eq!(tile(&one).expect("tile one")["focus_level"], "details");
    assert_eq!(tile(&two).expect("tile two")["focus_level"], "names");

    // Lower the other to Counts: it is a count and nothing else.
    let (_, focuses) = set_level(
        &mut admin,
        &tv.device_id,
        "host-b",
        Some("cody-2"),
        Some(Level::Counts),
    )
    .await
    .profile();
    assert_eq!(
        focuses,
        [
            focus_entry("host-b", "cody-1", Level::Details),
            focus_entry("host-b", "cody-2", Level::Counts)
        ]
    );
    let (body, text) = wall_text(rig, &tv).await;
    assert_eq!(
        tile_names(&body, "host-b"),
        std::slice::from_ref(&one),
        "{body}"
    );
    assert!(!text.contains("Project Two"), "{text}");
    assert_eq!(column_of(&body, "host-b")["counts"]["blocked"], 2, "{body}");
    assert_eq!(column_of(&body, "host-b")["level"], "names");

    // Clear the lowered one (level absent, with a tag): the tile is back.
    let (_, focuses) = set_level(&mut admin, &tv.device_id, "host-b", Some("cody-2"), None)
        .await
        .profile();
    assert_eq!(focuses, [focus_entry("host-b", "cody-1", Level::Details)]);
    let body = wall(rig, &tv).await;
    assert_eq!(tile_names(&body, "host-b"), [one, two.clone()]);

    // Clear the raised one: nothing is left.
    let (_, focuses) = set_level(&mut admin, &tv.device_id, "host-b", Some("cody-1"), None)
        .await
        .profile();
    assert!(focuses.is_empty(), "{focuses:?}");
    assert_eq!(stored(rig, &tv), TvProfile::default());
    let body = wall(rig, &tv).await;
    for t in column_of(&body, "host-b")["tiles"].as_array().unwrap() {
        assert_eq!(t["focus_level"], "names", "{t}");
    }
}

// Bites: `default` writing a level instead of removing the override, T6's defaults wrong (the
// primary or a names_hosts satellite not Names, another satellite not Counts), or `default:true`
// not reported.
#[tokio::test]
async fn default_restores_the_t6_level_and_reports_default_true() {
    let e = estate().await;
    let rig = &e.rig;
    rig.hub.set_tv_names_hosts(vec!["host-b".into()]);
    let _plain = of_kind(rig, "host-c", DeviceKind::Satellite);
    let own = own_label(rig).await;
    let mut admin = admin(rig).await;
    let tv = new_tv(rig, "Living Room");

    // Nothing set: every host is a default.
    let (hosts, focuses) = profile_of(&mut admin, &tv.device_id).await;
    assert!(focuses.is_empty());
    for (host, level) in [
        (own.as_str(), Level::Names),
        ("host-b", Level::Names),
        ("host-c", Level::Counts),
    ] {
        let h = host_entry(&hosts, host);
        assert_eq!((h.level, h.default), (level, true), "{host}: {hosts:?}");
    }

    // Move each away from its default, then restore it.
    for (host, away, back) in [
        (own.as_str(), Level::Counts, Level::Names),
        ("host-b", Level::Counts, Level::Names),
        ("host-c", Level::Details, Level::Counts),
    ] {
        let (hosts, _) = set_level(&mut admin, &tv.device_id, host, None, Some(away))
            .await
            .profile();
        let h = host_entry(&hosts, host);
        assert_eq!((h.level, h.default), (away, false), "{host}");
        let (hosts, _) = set_level(&mut admin, &tv.device_id, host, None, None)
            .await
            .profile();
        let h = host_entry(&hosts, host);
        assert_eq!((h.level, h.default), (back, true), "{host}");
    }
    assert_eq!(
        stored(rig, &tv),
        TvProfile::default(),
        "default stores nothing"
    );
    // The wall agrees.
    let body = wall(rig, &tv).await;
    assert_eq!(column_of(&body, "host-b")["level"], "names");
    assert_eq!(column_of(&body, "host-c")["level"], "counts");
    // Setting the default of a host that has no override changes nothing and is not an error.
    let again = set_level(&mut admin, &tv.device_id, "host-c", None, None)
        .await
        .profile();
    assert_eq!(host_entry(&again.0, "host-c").level, Level::Counts);
}

// ═════════════════════════════════════════════════════════════════════════════
// T7: local admin only
// ═════════════════════════════════════════════════════════════════════════════

// Bites: either verb served to a `Paired` peer (a phone setting what a TV shows).
#[tokio::test]
async fn a_paired_phone_cannot_set_or_read_a_tvs_profile_and_nothing_changes() {
    let rig = Rig::new().await;
    let tv = new_tv(&rig, "Living Room");
    let _sat = of_kind(&rig, "host-b", DeviceKind::Satellite);
    let before = seed_profile(&rig, &tv);
    let phone = rig.mint_device("iPhone");
    let mut conn = rig.device(&phone.token, &[], vec![Topic::Devices]).await;

    conn.send(&set_msg(
        "r1",
        &tv.device_id,
        "host-b",
        None,
        Some(Level::Hidden),
    ))
    .await;
    conn.send(&profile_msg("r2", &tv.device_id)).await;
    conn.sync().await;
    let frames = conn.take_all();
    assert_eq!(
        frames.iter().filter(|m| is_refusal(m)).count(),
        2,
        "each verb is refused: {frames:?}"
    );
    assert!(
        frames
            .iter()
            .all(|m| !matches!(m, ServerMsg::DeviceTvProfileResp { .. })),
        "a phone was answered a profile: {frames:?}"
    );
    for raw in &conn.raw {
        assert!(
            !raw.contains("Living Room"),
            "a TV name reached a phone: {raw}"
        );
        assert!(!raw.contains("cody-1"), "a profile reached a phone: {raw}");
    }
    assert_eq!(stored(&rig, &tv), before);

    // Control: the same verb from the local admin client is served.
    let mut admin = admin(&rig).await;
    let (hosts, focuses) = profile_of(&mut admin, &tv.device_id).await;
    assert_eq!(host_entry(&hosts, "host-b").level, Level::Details);
    assert_eq!(focuses, [focus_entry("host-b", "cody-1", Level::Names)]);
}

// Bites: a TV token admitted on the WebSocket and its verbs served (a TV changing its own
// profile); a profile written because the frame arrived before the close.
#[tokio::test]
async fn a_tvs_own_token_cannot_carry_either_verb_and_its_profile_is_unchanged() {
    let rig = Rig::new().await;
    let tv = new_tv(&rig, "Living Room");
    let _sat = of_kind(&rig, "host-b", DeviceKind::Satellite);
    let before = seed_profile(&rig, &tv);

    let mut ws = rig.device_raw(&tv.token).await;
    for msg in [
        set_msg("r1", &tv.device_id, "host-b", None, Some(Level::Details)),
        set_msg("r2", &tv.device_id, "host-b", Some("cody-1"), None),
        profile_msg("r3", &tv.device_id),
    ] {
        let _ = ws.try_send_text(serde_json::to_string(&msg).unwrap()).await;
    }
    assert_eq!(ws.expect_close().await, Some(CLOSE_UNAUTHORIZED));
    let frames = ws.take_all();
    assert!(
        frames
            .iter()
            .all(|m| !matches!(m, ServerMsg::DeviceTvProfileResp { .. })),
        "{frames:?}"
    );
    assert_eq!(stored(&rig, &tv), before);
}

/// A satellite on the primary's uplink at admin level `full` (copied from
/// `tests/tv_pairing.rs`), reading what the primary sends it.
struct UplinkSat {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    seen: Vec<Value>,
}

impl UplinkSat {
    async fn connect(primary: &Rig, name: &str) -> UplinkSat {
        let r = primary
            .registry
            .redeem_with_egress(
                name,
                DeviceKind::Satellite,
                Some(SatelliteAdmin::Full),
                Some(Egress::Work),
                None,
            )
            .expect("a satellite record");
        let mut req = format!("ws://127.0.0.1:{}", primary.ws_port)
            .into_client_request()
            .unwrap();
        req.headers_mut().insert(
            "Authorization",
            HeaderValue::from_str(&format!("Bearer {}", r.token)).unwrap(),
        );
        let (ws, _) = tokio_tungstenite::connect_async(req)
            .await
            .expect("the upgrade");
        let mut sat = UplinkSat {
            ws,
            seen: Vec::new(),
        };
        sat.send_value(
            serde_json::to_value(UplinkFrame::Client {
                msg: ClientMsg::Hello {
                    capabilities: vec![],
                    client_id: format!("raw-{name}"),
                    protocol_version: PROTOCOL_VERSION,
                    client_kind: None,
                    client_build: None,
                    role: Some(nostromo::ipc::protocol::HelloRole::Satellite {
                        host: name.to_string(),
                        egress: Egress::Work,
                    }),
                },
            })
            .unwrap(),
        )
        .await;
        sat.read_until(|m| m["type"] == "welcome").await;
        sat.send_msg(&Conn::subscribe(vec![Topic::Devices])).await;
        let host = name.to_string();
        Rig::wait_until("the satellite to be admitted", || {
            primary.hub.router().is_connected(&host)
        })
        .await;
        sat.sync().await;
        sat
    }

    async fn send_value(&mut self, frame: Value) {
        self.ws
            .send(Message::Text(frame.to_string()))
            .await
            .expect("send an uplink frame");
    }

    async fn send_msg(&mut self, msg: &ClientMsg) {
        let frame = serde_json::to_value(UplinkFrame::Client { msg: msg.clone() }).unwrap();
        self.send_value(frame).await;
    }

    async fn send_msg_with_origin(&mut self, msg: &ClientMsg, origin: &str) {
        let mut frame = serde_json::to_value(UplinkFrame::Client { msg: msg.clone() }).unwrap();
        frame["msg"]["origin"] = json!(origin);
        self.send_value(frame).await;
    }

    async fn read_until(&mut self, pred: impl Fn(&Value) -> bool) {
        loop {
            let item = tokio::time::timeout(READ_TIMEOUT, self.ws.next())
                .await
                .expect("timed out reading the uplink");
            match item {
                Some(Ok(Message::Text(t))) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    let msg = v["msg"].clone();
                    self.seen.push(msg.clone());
                    if pred(&msg) {
                        return;
                    }
                }
                Some(Ok(_)) => {}
                other => panic!("the uplink ended: {other:?}"),
            }
        }
    }

    /// A round trip with an answer at every level: everything sent before it has
    /// been handled and everything sent back is in `seen`.
    async fn sync(&mut self) {
        let rid = request_id();
        self.send_msg(&ClientMsg::DeviceRevoke {
            request_id: rid.clone(),
            device: format!("no-such-device-{rid}"),
        })
        .await;
        self.read_until(|m| m["request_id"] == json!(rid)).await;
    }
}

// Bites: the satellite arm of the device-admin dispatcher serving the TV profile verbs (at any
// admin level, `full` included), or `origin` making a relayed verb count.
#[tokio::test]
async fn a_satellite_uplink_cannot_set_or_read_a_tvs_profile_even_at_full_with_an_origin() {
    let rig = Rig::new().await;
    let tv = new_tv(&rig, "Living Room");
    let _sat_host = of_kind(&rig, "host-b", DeviceKind::Satellite);
    let before = seed_profile(&rig, &tv);
    let mut sat = UplinkSat::connect(&rig, "tokyo").await;

    let verbs = [
        set_msg("r1", &tv.device_id, "host-b", None, Some(Level::Hidden)),
        set_msg("r2", &tv.device_id, "host-b", Some("cody-1"), None),
        profile_msg("r3", &tv.device_id),
    ];
    for msg in &verbs {
        sat.send_msg(msg).await;
        sat.send_msg_with_origin(msg, "client-a").await;
    }
    sat.sync().await;

    let resp_tag = tag_of_profile_resp();
    for msg in &sat.seen {
        assert!(
            msg["type"] != json!(resp_tag),
            "a satellite was answered a TV profile verb: {msg}"
        );
    }
    assert_eq!(stored(&rig, &tv), before);
    // Control: the same satellite is a real, connected one that may use its verbs.
    sat.send_msg(&ClientMsg::DeviceList {
        request_id: "r4".into(),
    })
    .await;
    sat.read_until(|m| m["type"] == "devices").await;
}

// Bites: the kind gate letting an Apple TV send either verb (a phone must still be allowed
// them by the kind gate, so the refusal is the TV's).
#[test]
fn an_apple_tv_kind_is_allowed_neither_profile_verb() {
    for (name, msg) in [
        (
            "device_tv_set_level",
            set_msg("r", "dev", "host-b", None, Some(Level::Details)),
        ),
        (
            "device_tv_set_level (clear)",
            set_msg("r", "dev", "host-b", Some("t"), None),
        ),
        ("device_tv_profile", profile_msg("r", "dev")),
    ] {
        assert!(
            !kind_allows(DeviceKind::AppleTv, &msg),
            "an Apple TV was allowed {name}"
        );
        assert!(
            kind_allows(DeviceKind::Iphone, &msg),
            "a phone was refused {name} by the kind gate"
        );
    }
}

// Bites: any `/v1/tv/*` route reading a level, host, tag or profile from a request body (the
// TV may only ask for less, via `privacy`, and nothing else), or a route that sets a profile.
#[tokio::test]
async fn no_tv_route_changes_a_profile_whatever_a_tv_puts_in_the_body() {
    let e = estate().await;
    let rig = &e.rig;
    let tv = new_tv(rig, "Living Room");
    let before = seed_profile(rig, &tv);
    let own = own_label(rig).await;

    let bodies = [
        json!({}),
        json!({"hosts": {"host-b": "hidden"}, "level": "hidden", "profile": {"hosts": {"host-b": "hidden"}},
               "host": "host-b", "tag": "cody-1"}),
        json!({"hosts": ["host-b"], "level": "counts"}),
        json!({"profile": null}),
        json!({"profile": {"hosts": {own.clone(): "details"}, "focuses": {"host-b/cody-1": "hidden"}}}),
        json!({"device": tv.device_id, "host": "host-b", "level": "hidden"}),
        json!({"type": "device_tv_set_level", "request_id": "r", "device": tv.device_id,
               "host": "host-b", "level": "hidden"}),
        json!({"privacy": true, "level": "counts", "host": own}),
    ];
    let paths = [
        WALL,
        PAIR_POLL,
        "/v1/tv/profile",
        "/v1/tv/level",
        "/v1/tv/set_level",
        "/v1/tv/set-level",
        "/v1/tv/wall/level",
        "/v1/tv/profile/set",
    ];
    for path in paths {
        for body in &bodies {
            let resp = exchange(rig.ws_port, &post(path, Some(&tv.token), &body.to_string())).await;
            if !matches!(path, WALL | PAIR_POLL) {
                assert!(
                    resp.status >= 400,
                    "{path} {body} was served: {}",
                    resp.text()
                );
            }
            assert_eq!(stored(rig, &tv), before, "{path} {body}");
        }
    }
    // And the admin's view agrees.
    let mut admin = admin(rig).await;
    let (hosts, focuses) = profile_of(&mut admin, &tv.device_id).await;
    assert_eq!(host_entry(&hosts, "host-b").level, Level::Details);
    assert_eq!(focuses, [focus_entry("host-b", "cody-1", Level::Names)]);
}

// ═════════════════════════════════════════════════════════════════════════════
// T7: refusals
// ═════════════════════════════════════════════════════════════════════════════

// Bites: an unknown device answered as a profile or a success; a phone, an iPad or a satellite
// treated as a TV; a device matched loosely by name.
#[tokio::test]
async fn an_unknown_device_is_not_found_and_a_device_that_is_not_a_tv_is_not_a_tv() {
    let rig = Rig::new().await;
    let tv = new_tv(&rig, "Living Room");
    let _sat = of_kind(&rig, "host-b", DeviceKind::Satellite);
    let phone = rig.mint_device("iPhone");
    let ipad = of_kind(&rig, "iPad", DeviceKind::Ipad);
    let before = seed_profile(&rig, &tv);
    let mut admin = admin(&rig).await;

    for device in ["no-such-device", "Living", ""] {
        let r = set_level(&mut admin, device, "host-b", None, Some(Level::Hidden)).await;
        assert_eq!(r.refusal(), "not_found", "set {device:?}");
        let rid = request_id();
        let r = send_verb(&mut admin, &rid, profile_msg(&rid, device)).await;
        assert_eq!(r.refusal(), "not_found", "profile {device:?}");
    }
    for (what, device) in [
        ("phone id", phone.device_id.as_str()),
        ("phone name", "iPhone"),
        ("ipad id", ipad.device_id.as_str()),
        ("satellite name", "host-b"),
    ] {
        let r = set_level(&mut admin, device, "host-b", None, Some(Level::Hidden)).await;
        assert_eq!(r.refusal(), "not_a_tv", "set {what}");
        let rid = request_id();
        let r = send_verb(&mut admin, &rid, profile_msg(&rid, device)).await;
        assert_eq!(r.refusal(), "not_a_tv", "profile {what}");
    }
    assert_eq!(stored(&rig, &tv), before);
    // Control: the TV, by its exact name and by its id, is served.
    for device in [tv.name.as_str(), tv.device_id.as_str()] {
        let (hosts, _) = profile_of(&mut admin, device).await;
        assert_eq!(
            host_entry(&hosts, "host-b").level,
            Level::Details,
            "{device}"
        );
    }
}

// Bites: an unknown host label accepted (a typo silently writing a dead override), or a bad tag
// accepted; any refused set changing the profile.
#[tokio::test]
async fn an_unknown_host_or_a_malformed_tag_is_invalid_and_changes_nothing() {
    let rig = Rig::new().await;
    let tv = new_tv(&rig, "Living Room");
    let _sat = of_kind(&rig, "host-b", DeviceKind::Satellite);
    let before = seed_profile(&rig, &tv);
    let mut admin = admin(&rig).await;
    let (hosts_before, focuses_before) = profile_of(&mut admin, &tv.device_id).await;

    let long = "a".repeat(300);
    let cases: Vec<(&str, String, Option<String>)> = vec![
        ("unknown host", "host-zzz".into(), None),
        (
            "unknown host with a tag",
            "host-zzz".into(),
            Some("cody-1".into()),
        ),
        ("empty host", String::new(), None),
        ("a host in another case", "HOST-B".into(), None),
        ("tag with a slash", "host-b".into(), Some("a/b".into())),
        ("empty tag", "host-b".into(), Some(String::new())),
        ("too long a tag", "host-b".into(), Some(long)),
        ("tag with a newline", "host-b".into(), Some("a\nb".into())),
    ];
    for (what, host, tag) in cases {
        for level in [Some(Level::Details), None] {
            let r = set_level(&mut admin, &tv.device_id, &host, tag.as_deref(), level).await;
            assert_eq!(r.refusal(), "invalid", "{what} (level {level:?})");
        }
        assert_eq!(stored(&rig, &tv), before, "{what}");
    }
    let (hosts, focuses) = profile_of(&mut admin, &tv.device_id).await;
    assert_eq!((hosts, focuses), (hosts_before, focuses_before));

    // A tag need not name a focus that exists, and the primary is a host.
    let own = own_label(&rig).await;
    let (_, focuses) = set_level(
        &mut admin,
        &tv.device_id,
        "host-b",
        Some("not-a-focus-yet"),
        Some(Level::Counts),
    )
    .await
    .profile();
    assert!(
        focuses.contains(&focus_entry("host-b", "not-a-focus-yet", Level::Counts)),
        "{focuses:?}"
    );
    let (hosts, _) = set_level(&mut admin, &tv.device_id, &own, None, Some(Level::Counts))
        .await
        .profile();
    assert_eq!(host_entry(&hosts, &own).level, Level::Counts);
}

// Bites: a revoked TV still answering either verb or taking a write, or a refused write
// reaching its stored record.
#[tokio::test]
async fn a_revoked_tv_is_not_found_and_its_stored_profile_is_untouched() {
    let rig = Rig::new().await;
    let _sat = of_kind(&rig, "host-b", DeviceKind::Satellite);
    let tv = new_tv(&rig, "Old TV");
    let mut admin = admin(&rig).await;
    set_level(
        &mut admin,
        &tv.device_id,
        "host-b",
        None,
        Some(Level::Details),
    )
    .await
    .profile();
    rig.registry
        .revoke(&tv.device_id, RevokedBy::Operator)
        .unwrap();

    for device in [tv.device_id.as_str(), "Old TV"] {
        let r = set_level(&mut admin, device, "host-b", None, Some(Level::Hidden)).await;
        assert_eq!(r.refusal(), "not_found", "set {device}");
        let r = set_level(
            &mut admin,
            device,
            "host-b",
            Some("cody-1"),
            Some(Level::Names),
        )
        .await;
        assert_eq!(r.refusal(), "not_found", "set focus {device}");
        let rid = request_id();
        let r = send_verb(&mut admin, &rid, profile_msg(&rid, device)).await;
        assert_eq!(r.refusal(), "not_found", "profile {device}");
    }
    let file: Value =
        serde_json::from_str(&std::fs::read_to_string(&rig.registry_path).unwrap()).unwrap();
    let record = file["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == json!(tv.device_id))
        .expect("the revoked record is kept");
    assert_eq!(
        record["tv_profile"],
        json!({"hosts": {"host-b": "details"}}),
        "{record}"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// T7: persistence and the wire
// ═════════════════════════════════════════════════════════════════════════════

// Bites: a profile held in memory only (lost with the daemon), a reload that reads another
// shape, or a record from before TP3 failing to load or reading as something but defaults.
#[tokio::test]
async fn levels_survive_a_reload_of_devices_json_and_an_older_record_reads_as_defaults() {
    let rig = Rig::new().await;
    let _sat = of_kind(&rig, "host-b", DeviceKind::Satellite);
    let own = own_label(&rig).await;
    let tv = new_tv(&rig, "Living Room");
    let untouched = new_tv(&rig, "Other TV");
    let mut admin = admin(&rig).await;

    set_level(
        &mut admin,
        &tv.device_id,
        "host-b",
        None,
        Some(Level::Details),
    )
    .await
    .profile();
    set_level(&mut admin, &tv.device_id, &own, None, Some(Level::Counts))
        .await
        .profile();
    set_level(
        &mut admin,
        &tv.device_id,
        "host-b",
        Some("cody-1"),
        Some(Level::Names),
    )
    .await
    .profile();
    let live = profile_of(&mut admin, &tv.device_id).await;

    let mut want = TvProfile::default();
    want.hosts.insert("host-b".into(), Level::Details);
    want.hosts.insert(own.clone(), Level::Counts);
    want.focuses.insert("host-b/cody-1".into(), Level::Names);

    let reloaded = DeviceRegistry::load(&rig.registry_path).expect("devices.json loads");
    assert_eq!(reloaded.tv_wall_key(&tv.device_id).unwrap().profile, want);
    assert!(
        reloaded
            .tv_wall_key(&untouched.device_id)
            .unwrap()
            .profile
            .is_empty(),
        "another TV's profile is its own"
    );
    // What the admin sees is what is stored: host levels non-default exactly where set.
    let (hosts, focuses) = live;
    assert_eq!(
        (
            host_entry(&hosts, "host-b").level,
            host_entry(&hosts, "host-b").default
        ),
        (Level::Details, false)
    );
    assert_eq!(host_entry(&hosts, &own).level, Level::Counts);
    assert_eq!(focuses, [focus_entry("host-b", "cody-1", Level::Names)]);

    // A record written before this feature has no `tv_profile` at all.
    let mut file: Value =
        serde_json::from_str(&std::fs::read_to_string(&rig.registry_path).unwrap()).unwrap();
    let mut stripped = 0;
    for d in file["devices"].as_array_mut().unwrap() {
        if d.as_object_mut().unwrap().remove("tv_profile").is_some() {
            stripped += 1;
        }
    }
    assert!(stripped >= 1, "control: the file held a tv_profile");
    let old_path = rig.tmp.path().join("old-devices.json");
    std::fs::write(&old_path, file.to_string()).unwrap();
    let old = DeviceRegistry::load(&old_path).expect("an older file loads");
    assert_eq!(
        old.tv_wall_key(&tv.device_id).unwrap().profile,
        TvProfile::default()
    );

    // A TV nobody has set anything on: every host is a default, no focus is listed.
    let (hosts, focuses) = profile_of(&mut admin, &untouched.device_id).await;
    assert!(focuses.is_empty());
    assert!(!hosts.is_empty());
    assert!(hosts.iter().all(|h| h.default), "{hosts:?}");
}

// Bites: any rename, retype, reorder or addition on the reply (the tvOS and Mac apps decode these
// bytes), or an ordering that is not the primary first, then satellites by label, then focuses
// by host and tag. The primary's label and the device id are the only machine-specific values and
// are replaced by the placeholders the fixture uses.
#[tokio::test]
async fn the_profile_reply_is_the_bytes_of_the_fixture() {
    let rig = Rig::new().await;
    let own = own_label(&rig).await;
    let _b = of_kind(&rig, "host-b", DeviceKind::Satellite);
    let _c = of_kind(&rig, "host-c", DeviceKind::Satellite);
    let tv = new_tv(&rig, "Living Room");
    let mut admin = admin(&rig).await;

    // Set out of order, so the order the reply has is the daemon's own.
    set_level(
        &mut admin,
        &tv.device_id,
        "host-c",
        None,
        Some(Level::Hidden),
    )
    .await
    .profile();
    set_level(
        &mut admin,
        &tv.device_id,
        "host-b",
        None,
        Some(Level::Details),
    )
    .await
    .profile();
    set_level(
        &mut admin,
        &tv.device_id,
        "host-b",
        Some("focus-2"),
        Some(Level::Names),
    )
    .await
    .profile();
    set_level(
        &mut admin,
        &tv.device_id,
        "host-b",
        Some("focus-1"),
        Some(Level::Counts),
    )
    .await
    .profile();

    // Asked by id, so the `device` field is the id whether it echoes the request or resolves it.
    let reply = send_verb(&mut admin, "req-1", profile_msg("req-1", &tv.device_id)).await;
    let raw = match reply {
        Reply::Profile { raw, device, .. } => {
            assert_eq!(device, tv.device_id);
            raw
        }
        other => panic!("{other:?}"),
    };
    let placeholdered = raw
        .replace(&format!("\"{own}\""), "\"host-a\"")
        .replace(&tv.device_id, "dev_abcdefghijkl");
    let msg: ServerMsg = serde_json::from_str(&placeholdered)
        .unwrap_or_else(|e| panic!("a ServerMsg ({e}): {placeholdered}"));
    let mut have = serde_json::to_string_pretty(&msg).unwrap();
    have.push('\n');
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tv/profile-response.json");
    let want = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
    assert_eq!(have, want, "the reply is no longer the committed fixture");
    // The frame on the wire carries exactly the fixture's keys and nothing else.
    let wire: Value = serde_json::from_str(&placeholdered).unwrap();
    let fixture: Value = serde_json::from_str(&want).unwrap();
    assert_eq!(wire, fixture, "{placeholdered}");
}

// Bites: a revoked satellite's override dropped from the reply (the admin could never clear
// it), or a host with an override but no registration left out.
#[tokio::test]
async fn a_host_with_an_override_stays_listed_after_its_satellite_is_revoked() {
    let rig = Rig::new().await;
    let sat = of_kind(&rig, "host-c", DeviceKind::Satellite);
    let tv = new_tv(&rig, "Living Room");
    let mut admin = admin(&rig).await;
    set_level(
        &mut admin,
        &tv.device_id,
        "host-c",
        None,
        Some(Level::Details),
    )
    .await
    .profile();
    let (hosts, _) = profile_of(&mut admin, &tv.device_id).await;
    assert!(hosts.iter().any(|h| h.host == "host-c"));

    rig.registry
        .revoke(&sat.device_id, RevokedBy::Operator)
        .unwrap();
    let (hosts, _) = profile_of(&mut admin, &tv.device_id).await;
    let h = host_entry(&hosts, "host-c");
    assert_eq!((h.level, h.default), (Level::Details, false), "{hosts:?}");

    // Clearing it removes the host from the list: it is neither a satellite nor overridden.
    let (hosts, _) = set_level(&mut admin, &tv.device_id, "host-c", None, None)
        .await
        .profile();
    assert!(hosts.iter().all(|h| h.host != "host-c"), "{hosts:?}");
}
