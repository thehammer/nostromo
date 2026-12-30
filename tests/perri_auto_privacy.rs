//! The privacy proof of Perri's **auto mode** (`docs/perri-auto-mode.md`): what
//! it knows of a decision and of the account behind the token stays where the
//! plan puts it, whichever kind of Mac it runs on.
//!
//! A personal satellite `mac-p` and a work-egress one `mac-w` each live one
//! life of the permission: turned on at the Mac, a review posted, the
//! operator's own PR left alone, a review GitHub refuses (it turns itself off),
//! turned on again, turned off from a View-tier phone; the personal one is also
//! turned on and kept on from an accepted Act phone. Each decision's title,
//! draft, inline comment, path and reasoning, the GitHub login, and what GitHub
//! said in its refusal carry a canary of their own, assembled at run time.
//! Channels, all of one scenario:
//!
//! 1. every frame of each uplink, verbatim (a tap), the published card first;
//! 2. every frame the primary wrote to three devices and to a TCP peer;
//! 3. the primary's broadcast channel, which is the push engine's input;
//! 4. the primary's retained frames, and every file it has on disk;
//! 5. Device activity on the primary, and on each Mac;
//! 6. each Mac's audit file: repository, number, head and review id only;
//! 7. a TRACE-level capture of every log line of every daemon;
//! 8. the CLI's `status`, `off` and `log`.
//!
//! Each `#[test]` runs the scenario again and asserts one channel, so a failure
//! names the leak.
//!
//! One frame of a **personal** Mac does carry a title and a reasoning: job 4's
//! `perri_device_state` (`tests/perri_device_privacy.rs` is its proof). It is
//! set apart here and held to that.

#![recursion_limit = "512"]
#![allow(
    dead_code,
    unused_imports,
    clippy::type_complexity,
    clippy::result_large_err,
    clippy::too_many_arguments
)]

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;
#[path = "support/perri_run_fakes.rs"]
mod perri_fakes;

include!("support/act_world.rs");
include!("support/perri_auto_world.rs");

use nostromo::ipc::act::ActivityKind;
use nostromo::ipc::client::DaemonClient;
use nostromo::ipc::peer::{
    is_uplink_metadata_shape, may_receive, outbound, redact_for_uplink_metadata, PeerTrust,
    SensitiveTags,
};

/// What one Mac left behind.
struct MacSeen {
    name: &'static str,
    c: Canaries,
    /// Every frame it sent up, verbatim.
    uplink: Vec<String>,
    activity: String,
    audit: String,
    /// The CLI's whole output: `status` while it was on and after, `log`, `off`.
    cli: String,
    posts: usize,
}

struct Observed {
    personal: MacSeen,
    work: MacSeen,
    /// The names of the phone that turned both off and of the Act phone.
    view_name: String,
    act_name: String,
    /// What the primary wrote, receiver by receiver.
    wires: Vec<(&'static str, Vec<String>)>,
    broadcast: Vec<ServerMsg>,
    retained: Vec<String>,
    primary_activity: String,
    /// Every file under the primary's directory, as text.
    primary_files: Vec<(PathBuf, String)>,
    logs: String,
}

impl Observed {
    fn macs(&self) -> [&MacSeen; 2] {
        [&self.personal, &self.work]
    }
}

async fn cli_status(mac: &AutoSat) -> String {
    let cli = DaemonClient::connect(&mac.sat.socket).await.unwrap();
    let mut out = Vec::new();
    nostromo::perri_auto::cli::status(&cli, &mut out)
        .await
        .unwrap();
    String::from_utf8(out).unwrap()
}

/// The life both Macs live. Returns with it off, by `phone`.
async fn live(mac: &mut AutoSat, phone: &mut Phone) -> String {
    mac.arm_at_mac().await;
    mac.post(1).await;
    let mut cli = cli_status(mac).await;
    mac.propose(mac.c.decision(OWN_PR));
    Rig::wait_until("the operator's own PR to be left alone", || {
        !mac.audited(AuditEvent::Skipped).is_empty()
    })
    .await;
    mac.gh.refuse_next_post(403);
    mac.propose(mac.c.decision(3));
    Rig::wait_until("the refusal to turn it off", || {
        mac.status() == AutoStatus::Tripped
    })
    .await;
    mac.arm_at_mac().await;
    let (id, msg) = off_msg(&mac.name);
    phone.conn.send(&msg).await;
    assert_eq!(
        last_word(phone, &id).await,
        answered(&phone.name.clone(), "off")
    );
    cli.push_str(&cli_status(mac).await);
    let client = DaemonClient::connect(&mac.sat.socket).await.unwrap();
    let mut out = Vec::new();
    nostromo::perri_auto::cli::log(&client, None, 200, &mut out)
        .await
        .unwrap();
    nostromo::perri_auto::cli::off(&client, &mut out)
        .await
        .unwrap();
    cli.push_str(&String::from_utf8(out).unwrap());
    cli
}

fn files_under(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            files_under(&entry.path(), out);
        } else if kind.is_file() {
            let bytes = std::fs::read(entry.path()).unwrap_or_default();
            out.push((entry.path(), String::from_utf8_lossy(&bytes).into_owned()));
        }
    }
}

async fn scenario() -> Observed {
    install_log_capture();
    let primary = Rig::new().await;
    let mut broadcast_rx = primary.server.tx.subscribe();
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut personal = join_auto(&primary, PERSONAL, Egress::Personal).await;
    let mut work = join_auto(&primary, WORK, Egress::Work).await;

    let view_name = canary("view");
    let act_name = canary("act");
    let mut view = device_of(&primary, &view_name, DeviceKind::Iphone).await;
    let mut ipad = device_of(&primary, "View iPad", DeviceKind::Ipad).await;
    let mut act = Phone::new(&primary, &act_name).await;
    let key = DeviceKey::new();
    grant_act(&mut admin, &mut act, &key).await;
    personal.app.accept_and_check(&act.id, &key, true).await;
    act.state("the personal Mac accepting", |s| s.hosts == [PERSONAL])
        .await;
    let mut tcp = primary.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;

    let personal_cli = live(&mut personal, &mut view).await;
    let work_cli = live(&mut work, &mut view).await;
    // The Act phone's two verbs, taken by the personal Mac and refused for the
    // work one; and a review posted under the arming it gave.
    for (host, op, want) in [
        (PERSONAL, AutoOp::Arm, answered(&act_name, "on")),
        (
            PERSONAL,
            AutoOp::Reconfirm,
            answered(&act_name, "reconfirmed"),
        ),
        (WORK, AutoOp::Arm, refused(ActRefusal::EgressMetadata)),
    ] {
        let (id, msg) = auto_msg(&key, &act.id, host, op);
        act.conn.send(&msg).await;
        assert_eq!(last_word(&mut act, &id).await, want, "{host} {op:?}");
        // A device's signed verbs are taken one every two seconds.
        tokio::time::sleep(Duration::from_millis(2200)).await;
    }
    personal.post(4).await;
    for conn in [&mut view.conn, &mut ipad.conn, &mut act.conn] {
        card_where(conn, PERSONAL, "the last card", |c| {
            c.state == AutoStatus::On
                && c.posts_since_armed == 1
                && c.armed_by == Some(By::device(&act_name))
        })
        .await;
        card_where(conn, WORK, "the work Mac's last card", |c| {
            c.state == AutoStatus::Off && c.ended_by.is_some()
        })
        .await;
    }

    // Everything else gets a moment to (wrongly) arrive.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let mut again = view.second_connection(&primary).await;
    for conn in [
        &mut view.conn,
        &mut ipad.conn,
        &mut act.conn,
        &mut again.conn,
        &mut tcp,
    ] {
        conn.sync().await;
    }
    let mut broadcast = Vec::new();
    loop {
        use tokio::sync::broadcast::error::TryRecvError;
        match broadcast_rx.try_recv() {
            Ok(m) => broadcast.push(m),
            Err(TryRecvError::Lagged(n)) => panic!("{n} broadcasts were not seen"),
            Err(_) => break,
        }
    }
    let mut primary_files = Vec::new();
    files_under(primary.tmp.path(), &mut primary_files);
    let seen = |name, mac: &AutoSat, cli| {
        mac.gh.assert_only_reviews();
        MacSeen {
            name,
            c: mac.c.clone(),
            uplink: mac.tap.sent(),
            activity: raw_log(&sat_log(&mac.sat)),
            audit: raw_log(&mac.audit_path()),
            cli,
            posts: mac.gh.posts().len(),
        }
    };
    Observed {
        personal: seen(PERSONAL, &personal, personal_cli),
        work: seen(WORK, &work, work_cli),
        view_name,
        act_name,
        wires: vec![
            ("the View iPhone", view.conn.raw.clone()),
            ("the iPad", ipad.conn.raw.clone()),
            ("the Act iPhone", act.conn.raw.clone()),
            ("a phone that connected at the end", again.conn.raw.clone()),
            ("a TCP peer", tcp.raw.clone()),
        ],
        broadcast,
        retained: primary
            .server
            .retained_frames()
            .iter()
            .map(|m| serde_json::to_string(m).unwrap())
            .collect(),
        primary_activity: raw_log(&primary_log(&primary)),
        primary_files,
        logs: captured_logs(),
    }
}

/// Assert that no frame of `frames` quotes a canary of the work Mac, and none
/// of the personal one but in its own `perri_device_state`, which may show a
/// title and a reasoning (and which PR) and never a draft or the login.
fn assert_no_leak(o: &Observed, what: &str, frames: &[String]) {
    for f in frames {
        assert_eq!(
            o.work.c.found_in(f),
            Vec::<&str>::new(),
            "{what}, of the work Mac: {f}"
        );
        let mut found = o.personal.c.found_in(f);
        let v: Value = serde_json::from_str(f).unwrap();
        let ty = |v: &Value| v["type"].as_str().unwrap_or_default().to_string();
        let ty = if v.get("uplink").is_some() {
            ty(&v["msg"])
        } else {
            ty(&v)
        };
        match ty.as_str() {
            "perri_device_state" => {
                let shown = [
                    "title",
                    "reasoning",
                    "author",
                    "repository",
                    "head",
                    "PR number",
                ];
                found.retain(|x| !shown.contains(x));
            }
            // The Mac it ran on may name itself, to the operator's own devices.
            CARD => found.retain(|x| *x != "the Mac's own name"),
            _ => {}
        }
        assert_eq!(
            found,
            Vec::<&str>::new(),
            "{what}, of the personal Mac: {f}"
        );
    }
}

// ── (0) the scenario did what it says ─────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_macs_posted_were_refused_and_ended_as_the_scenario_says() {
    let o = scenario().await;
    assert_eq!((o.personal.posts, o.work.posts), (2, 1));
    for mac in o.macs() {
        let events: BTreeSet<String> = mac
            .audit
            .lines()
            .map(|l| {
                let row: Value = serde_json::from_str(l).unwrap();
                row["event"].as_str().unwrap().to_string()
            })
            .collect();
        for event in [
            "armed",
            "posted",
            "skipped",
            "not_posted",
            "tripped",
            "turned_off",
        ] {
            assert!(
                events.contains(event),
                "{}: no {event}: {events:?}",
                mac.name
            );
        }
        assert!(mac.uplink.iter().any(|f| f.contains(CARD)), "{}", mac.name);
    }
    // The capture hears what auto mode logs.
    assert!(o.logs.contains("auto mode"), "no auto-mode line was logged");
}

// ── (1) the uplinks ───────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_frame_a_mac_sends_up_carries_a_decisions_text_or_the_login() {
    let o = scenario().await;
    for mac in o.macs() {
        assert_no_leak(&o, &format!("{} sent up", mac.name), &mac.uplink);
    }
    // The work Mac publishes no device's name; its card names nobody.
    for f in &o.work.uplink {
        let v: Value = serde_json::from_str(f).unwrap();
        assert!(!f.contains(&o.act_name), "{f}");
        if v["uplink"] == "publish" {
            assert!(!f.contains(&o.view_name), "{f}");
        }
        if v["msg"]["type"] == CARD {
            assert_eq!(out_of_work_shape(&v["msg"]["auto"]), Vec::<String>::new());
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_personal_macs_card_has_the_cards_fields_and_nothing_else() {
    let o = scenario().await;
    let cards: Vec<Value> = o
        .personal
        .uplink
        .iter()
        .map(|f| serde_json::from_str::<Value>(f).unwrap())
        .filter(|f| f["msg"]["type"] == CARD)
        .map(|f| f["msg"]["auto"].clone())
        .collect();
    assert!(cards.len() >= 5, "{cards:#?}");
    let names = [
        "",
        o.personal.c.mac.as_str(),
        o.view_name.as_str(),
        o.act_name.as_str(),
    ];
    for card in &cards {
        // But for the two names and what a device may do here, it is a work
        // Mac's card.
        let mut bare = card.clone();
        for by in ["armed_by", "ended_by"] {
            if let Some(by) = bare.get_mut(by) {
                let name = by["name"].as_str().unwrap().to_string();
                assert!(names.contains(&name.as_str()), "{card}");
                by["name"] = json!("");
            }
        }
        let arm = bare["device_arm"].as_str().unwrap().to_string();
        assert!(
            ["allowed", "not_configured_at_mac", "unavailable"].contains(&arm.as_str()),
            "{card}"
        );
        bare["device_arm"] = json!("at_mac_only");
        assert_eq!(out_of_work_shape(&bare), Vec::<String>::new(), "{card}");
    }
}

// ── (2) the primary's writes ──────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_the_primary_writes_to_a_device_or_a_tcp_peer_carries_a_canary() {
    let o = scenario().await;
    for (who, frames) in &o.wires {
        assert_no_leak(&o, who, frames);
        let cards = frames.iter().filter(|f| frame_type(f) == CARD).count();
        if *who == "a TCP peer" {
            assert_eq!(cards, 0);
        } else {
            assert!(cards >= 2, "{who} was shown {cards} cards");
        }
    }
}

// ── (3) the push engine ───────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_push_engine_hears_no_canary_and_makes_nothing_of_a_card() {
    use nostromo::push::{Dispatched, PushEngine};
    let o = scenario().await;
    let json: Vec<String> = o
        .broadcast
        .iter()
        .map(|m| serde_json::to_string(m).unwrap())
        .collect();
    assert_no_leak(&o, "the primary's broadcast", &json);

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
    let mut cards = 0;
    for m in &o.broadcast {
        if matches!(m, ServerMsg::PerriAutoStatus { .. }) {
            cards += 1;
            assert!(!engine.ingest(m.clone(), chrono::Utc::now()), "{m:?}");
        }
    }
    assert!(cards >= 10, "{cards} cards");
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let key = DeviceKey::new();
    for msg in [
        off_msg(WORK).1,
        auto_msg(&key, "d1", PERSONAL, AutoOp::Arm).1,
        ClientMsg::PerriAutoGet {
            request_id: "r".into(),
        },
    ] {
        assert_eq!(
            engine.dispatch(&msg, PeerTrust::Paired, Some("d1"), &tx),
            Dispatched::NotHandled,
            "{msg:?}"
        );
    }
}

// ── (4), (5) what the primary keeps ───────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_primary_keeps_the_cards_in_memory_only_and_no_canary_anywhere() {
    let o = scenario().await;
    assert_no_leak(&o, "the primary keeps", &o.retained);
    assert_eq!(
        o.retained.iter().filter(|f| frame_type(f) == CARD).count(),
        2,
        "the newest card of each Mac"
    );
    let digest = nostromo::perri_auto::scope_digest(nostromo::perri_auto::AUTO_RULES_VERSION);
    assert!(!o.primary_files.is_empty());
    for (path, text) in &o.primary_files {
        let path = path.display();
        assert!(!text.contains(&digest) && !text.contains(CARD), "{path}");
        assert!(!text.contains("posts_since_armed"), "{path}");
        for mac in o.macs() {
            assert_eq!(mac.c.found_in(text), Vec::<&str>::new(), "{path}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn device_activity_on_the_primary_has_no_line_of_a_macs_auto_mode() {
    let o = scenario().await;
    for mac in o.macs() {
        assert_eq!(
            mac.c.found_in(&o.primary_activity),
            Vec::<&str>::new(),
            "{}",
            o.primary_activity
        );
    }
    for line in o.primary_activity.lines() {
        let kind = serde_json::from_str::<Value>(line).unwrap()["kind"].to_string();
        // Each Mac's own log says what its auto mode did.
        for theirs in [
            "auto_posted",
            "auto_mode_tripped",
            "auto_mode_lapsed",
            "auto_skipped",
        ] {
            assert!(!kind.contains(theirs), "{line}");
        }
    }
    for mac in o.macs() {
        assert!(mac.activity.contains("auto_posted"), "{}", mac.activity);
        for text in mac.c.text() {
            assert!(!mac.activity.contains(text), "{text}: {}", mac.activity);
        }
    }
}

// ── (6) the audit file ────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_audit_file_names_the_pr_the_head_and_the_review_and_no_text() {
    let o = scenario().await;
    let allowed = |event: &str| -> &'static [&'static str] {
        match event {
            "armed" | "reconfirmed" | "turned_off" => {
                &["at", "event", "by", "grant_id", "rules_version"]
            }
            "tripped" | "lapsed" => &["at", "event", "by", "grant_id", "rules_version", "reason"],
            "posted" => &[
                "at",
                "event",
                "grant_id",
                "decision_id",
                "repo",
                "number",
                "head",
                "review_event",
                "review_id",
                "text_sha256",
                "confidence",
            ],
            "not_posted" => &[
                "at",
                "event",
                "grant_id",
                "decision_id",
                "repo",
                "number",
                "head",
                "review_event",
                "text_sha256",
                "confidence",
                "code",
            ],
            "skipped" => &[
                "at",
                "event",
                "decision_id",
                "repo",
                "number",
                "head",
                "reason",
            ],
            other => panic!("an event the plan does not have: {other}"),
        }
    };
    for mac in o.macs() {
        for text in mac.c.text() {
            assert!(!mac.audit.contains(text), "{}: {text}", mac.name);
        }
        assert!(!mac.audit.contains(&mac.c.author), "{}", mac.name);
        for line in mac.audit.lines() {
            let row: Value = serde_json::from_str(line).unwrap();
            let row = row.as_object().unwrap();
            let keys = allowed(row["event"].as_str().unwrap());
            for (key, v) in row {
                assert!(keys.contains(&key.as_str()), "{key} in {line}");
                let ok = match key.as_str() {
                    "repo" => v == mac.c.repo.as_str(),
                    "head" => v == mac.c.head.as_str(),
                    "number" => (mac.c.number..mac.c.number + 9).contains(&v.as_u64().unwrap()),
                    "review_id" => {
                        (mac.c.review_id..mac.c.review_id + 9).contains(&v.as_u64().unwrap())
                    }
                    "by" => [mac.c.mac.as_str(), &o.view_name, &o.act_name, ""]
                        .contains(&v["name"].as_str().unwrap()),
                    _ => mac.c.found_in(&v.to_string()).is_empty(),
                };
                assert!(ok, "{key}: {v} in {line}");
            }
        }
    }
}

// ── (7) the logs, (8) the CLI ─────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_log_line_of_any_daemon_carries_a_decisions_text_the_login_or_what_github_said() {
    let o = scenario().await;
    for mac in o.macs() {
        for text in mac.c.text() {
            let lines: Vec<&str> = o.logs.lines().filter(|l| l.contains(text)).collect();
            assert!(lines.is_empty(), "{}: {lines:#?}", mac.name);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_cli_prints_no_text_and_no_login() {
    let o = scenario().await;
    for mac in o.macs() {
        assert!(mac.cli.contains("Auto mode: on"), "{}", mac.cli);
        assert!(mac.cli.contains("Auto mode: off"), "{}", mac.cli);
        // The log row of the review it posted names it...
        let c = &mac.c;
        let row = format!("{}#{}", c.repo, c.number + 1);
        assert!(mac.cli.contains(&row), "{}", mac.cli);
        assert!(mac.cli.contains(&format!("review {}", c.review_id)));
        // ...and nothing printed quotes what it said.
        for text in c.text() {
            assert!(!mac.cli.contains(text), "{text}: {}", mac.cli);
        }
        assert!(!mac.cli.contains(&c.author), "{}", mac.cli);
        // The head is cut short.
        assert!(!mac.cli.contains(&c.head), "{}", mac.cli);
    }
}

// ── the local frames ──────────────────────────────────────────────────────────

/// The whole state and the audit's rows (the account, repositories and PRs are
/// in them) are for local peers: no network trust is ever written one, and no
/// uplink publishes one.
#[tokio::test]
async fn the_local_state_and_the_audit_rows_reach_no_network_peer_and_no_uplink() {
    let account = canary("account");
    let state: AutoState = serde_json::from_value(json!({
        "state": "on", "posts_since_armed": 1, "rules_version": 1,
        "scope_digest": nostromo::perri_auto::scope_digest(1),
        "configured_at_mac": true, "account": account,
        "host_egress": "personal", "device_arm": "allowed",
    }))
    .unwrap();
    let row: AuditRow = serde_json::from_value(json!({
        "at": "2026-12-01T12:00:00Z", "event": "posted", "repo": "owner/repo", "number": 12,
        "head": "a".repeat(40), "review_id": 99,
    }))
    .unwrap();
    let frames = [
        ServerMsg::PerriAutoState {
            request_id: Some("r".into()),
            auto: Some(state.clone()),
            error: None,
        },
        ServerMsg::PerriAutoState {
            request_id: None,
            auto: Some(state),
            error: None,
        },
        ServerMsg::PerriAutoState {
            request_id: Some("r".into()),
            auto: None,
            error: Some(AutoSetError::NotOperatorApp),
        },
        ServerMsg::PerriAutoLogRows {
            request_id: "r".into(),
            rows: vec![row],
        },
        ServerMsg::PerriAutoLogRows {
            request_id: "r".into(),
            rows: vec![],
        },
    ];
    let tags = SensitiveTags::default();
    let levels = [
        SatelliteAdmin::Off,
        SatelliteAdmin::ReadOnly,
        SatelliteAdmin::RevokeOnly,
        SatelliteAdmin::Full,
    ];
    let mut network = vec![PeerTrust::Tcp, PeerTrust::Paired, PeerTrust::Routed];
    network.extend(levels.map(|admin| PeerTrust::Satellite { admin }));
    for f in &frames {
        for trust in &network {
            assert!(!may_receive(*trust, f, &tags), "{trust:?}: {f:?}");
            assert!(
                outbound(*trust, f.clone(), &tags).is_none(),
                "{trust:?}: {f:?}"
            );
        }
        for trust in [PeerTrust::OperatorApp, PeerTrust::LocalOther] {
            assert!(may_receive(trust, f, &tags), "{trust:?}: {f:?}");
        }
        assert!(redact_for_uplink_metadata(f.clone(), &[7; 32], &tags).is_none());
        assert!(!is_uplink_metadata_shape(f));
    }

    // Asked for over the network, by a paired phone and by a TCP peer of a
    // primary: neither is answered with one.
    let primary = Rig::new().await;
    let mut phone = Phone::new(&primary, PHONE).await;
    let mut tcp = primary.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;
    for conn in [&mut phone.conn, &mut tcp] {
        for msg in [
            ClientMsg::PerriAutoGet {
                request_id: "r1".into(),
            },
            ClientMsg::PerriAutoLog {
                request_id: "r2".into(),
                since_ms: None,
                limit: 10,
            },
            ClientMsg::PerriAutoSet {
                request_id: "r3".into(),
                enabled: false,
                reconfirm: false,
                scope_digest: None,
                operator_nonce: None,
            },
        ] {
            conn.send(&msg).await;
        }
        conn.sync().await;
        for f in &conn.raw {
            let ty = frame_type(f);
            assert!(
                ty != "perri_auto_state" && ty != "perri_auto_log_rows",
                "{f}"
            );
        }
    }
}
