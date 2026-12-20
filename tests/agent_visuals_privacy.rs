//! The privacy proof of **agent visuals** (V-S1, the wire): a picture an agent
//! offers on a personal Mac leaves it only when the operator taps Show, and then
//! goes to the one connection that asked (`docs/agent-visuals.md`, "Privacy" and
//! "What the tests prove").
//!
//! One scenario with real daemons: a primary, a personal satellite "kobe" (its
//! own picture store, a hermetic fake `claude` behind the focus `coordinator`),
//! two paired iPhones, the primary's Mac app, a TCP peer and a plain local peer.
//! The picture is offered through the REAL `nostromo.show_picture` tool: it
//! lives in a folder and under a file name that carry a canary assembled at run
//! time, and its pixels are noise, so a run of the delivered bytes (raw, and as
//! base64) is a fingerprint. The session then replays the tool call (whose input
//! carries the path) and its result, as the CLI would write them.
//!
//! Each channel is searched for the canary AND for runs of the delivered bytes:
//!
//! * BEFORE Show: every device, the Mac app, the TCP and local peers, the
//!   primary's broadcast channel and replay rings, every file the primary
//!   wrote, and the captured log;
//! * Show: `visual_data` reaches the asking connection and no other (and the
//!   search is known to work: the asker's frame holds the bytes);
//! * AFTER Show: the same primary channels again, and the device activity log.
//!   One `visual shown` line (host, tag, visual id, byte count) is expected.
//!
//! And the people who must never see an offer: a work satellite (its tool is
//! refused `work_mac`, nothing a forged transcript says about a picture reaches
//! the primary), a Watch and an Unknown kind (neither holds a WebSocket, so
//! neither is sent a conversation), the watch's HTTP payload, and, with
//! no approval card asked for, every device when the CLI asks permission for the
//! tool with the path in its input.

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
#[path = "support/visual_sources.rs"]
mod make;
#[path = "support/watch_rig.rs"]
mod watch;

include!("support/agent_visuals_world.rs");

use nostromo::ipc::codec::{read_frame, write_frame};
use tokio::net::UnixStream;

// ── the scenario ──────────────────────────────────────────────────────────────

/// What every channel held at one moment.
struct Channels {
    phone: Vec<String>,
    phone2: Vec<String>,
    mac: Vec<String>,
    tcp: Vec<String>,
    plain: Vec<String>,
    broadcast: Vec<String>,
    ring: Vec<String>,
    /// The captured log's lines that hold a needle.
    log_leaks: Vec<String>,
    /// The files the primary wrote that hold a needle (in name or bytes).
    file_leaks: Vec<PathBuf>,
    file_count: usize,
    /// The device activity log, as written.
    activity: String,
}

struct Observed {
    needles: Needles,
    visual_id: String,
    /// The delivered picture's size, as the store holds it.
    stored_len: usize,
    before: Channels,
    after: Channels,
    /// What the phone was answered.
    answer: ServerMsg,
    /// The blocks the phone's connection was sent, before the Show.
    phone_blocks: Vec<TurnBlock>,
}

fn decoded(raw: &[String]) -> Vec<ServerMsg> {
    raw.iter()
        .map(|r| serde_json::from_str(r).expect("a frame"))
        .collect()
}

async fn observe(
    w: &mut World,
    tcp: &mut Conn,
    plain: &mut Conn,
    rx: &mut tokio::sync::broadcast::Receiver<ServerMsg>,
    needles: &Needles,
) -> Channels {
    let phone = frames_of(&mut w.phone.conn).await;
    let phone2 = frames_of(&mut w.phone2.conn).await;
    let mac = frames_of(&mut w.mac).await;
    let tcp = frames_of(tcp).await;
    let plain = frames_of(plain).await;
    let broadcast = drain(rx);
    let mut ring = ring_frames(&w.primary.server);
    let mut fresh = w.primary.unix(vec![], false).await;
    ring.extend(frames_of(&mut fresh).await);
    let log_lines: Vec<String> = captured_logs().lines().map(str::to_string).collect();
    let file_leaks = needles.leaking_files(w.primary.tmp.path());
    let mut files = Vec::new();
    files_under(w.primary.tmp.path(), &mut files);
    let activity = files
        .iter()
        .find(|p| p.file_name().is_some_and(|n| n == "device-activity.jsonl"))
        .map(|p| std::fs::read_to_string(p).unwrap_or_default())
        .unwrap_or_default();
    Channels {
        phone,
        phone2,
        mac,
        tcp,
        plain,
        broadcast,
        ring,
        log_leaks: needles.leaks(&log_lines),
        file_leaks,
        file_count: files.len(),
        activity,
    }
}

async fn scenario() -> Observed {
    install_log_capture();
    let mut w = World::new().await;
    let mut tcp = w.primary.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;
    let mut plain = w.primary.unix(vec![], false).await;
    let mut rx = w.primary.server.tx.subscribe();

    let offered = w.offer().await;
    let needles = w.needles(&offered);
    assert!(
        offered.stored.len() > 400,
        "a picture with bytes of its own: {}",
        offered.stored.len()
    );

    tokio::time::sleep(Duration::from_millis(1200)).await;
    w.primary.server.broadcast(ServerMsg::Pong);
    let before = observe(&mut w, &mut tcp, &mut plain, &mut rx, &needles).await;
    let phone_blocks = blocks_in(&decoded(&before.phone));

    // The tap.
    let show_id = tap(&mut w.phone.conn, Some(HOST), TAG, &offered.visual_id).await;
    let answer = answer_to(&mut w.phone.conn, &show_id).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    w.primary.server.broadcast(ServerMsg::Pong);
    let after = observe(&mut w, &mut tcp, &mut plain, &mut rx, &needles).await;

    Observed {
        needles,
        visual_id: offered.visual_id,
        stored_len: offered.stored.len(),
        before,
        after,
        answer,
        phone_blocks,
    }
}

fn assert_no_leaks(what: &str, leaks: Vec<String>) {
    assert!(
        leaks.is_empty(),
        "{what} holds the canary or the picture: {leaks:#?}"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// before Show
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn before_show_the_phones_were_told_of_the_picture_and_nothing_of_it() {
    let o = scenario().await;
    // The offer is real: the phone was sent the call (without the path) and the note.
    assert!(
        o.phone_blocks.iter().any(|b| matches!(
            b,
            TurnBlock::ToolCall { tool_name, .. } if tool_name == TOOL
        )),
        "the phone saw the tool call: {:#?}",
        o.phone_blocks
    );
    let offer = o.phone_blocks.iter().find_map(|b| match b {
        TurnBlock::Note {
            note_kind: NoteKind::Visual,
            visual: Some(v),
            ..
        } => Some(v),
        _ => None,
    });
    assert_eq!(
        offer.map(|v| v.visual_id.as_str()),
        Some(o.visual_id.as_str()),
        "the phone saw the offer"
    );
    // And not the canary (the path rode in the call's input) nor a byte of it.
    assert_no_leaks("the sending phone", o.needles.leaks(&o.before.phone));
    assert_no_leaks("the second phone", o.needles.leaks(&o.before.phone2));
}

#[tokio::test]
async fn before_show_the_mac_app_the_tcp_peer_and_a_local_peer_hold_neither() {
    let o = scenario().await;
    for (what, frames) in [
        ("the primary's Mac app", &o.before.mac),
        ("a TCP peer", &o.before.tcp),
        ("a plain local peer", &o.before.plain),
    ] {
        assert_no_leaks(what, o.needles.leaks(frames));
    }
}

#[tokio::test]
async fn before_show_the_primarys_channels_files_and_log_hold_neither() {
    let o = scenario().await;
    assert_no_leaks(
        "the primary's broadcast channel",
        o.needles.leaks(&o.before.broadcast),
    );
    assert_no_leaks(
        "the primary's replay rings",
        o.needles.leaks(&o.before.ring),
    );
    assert_no_leaks("the captured log", o.before.log_leaks.clone());
    assert!(
        o.before.file_count > 0,
        "the primary wrote files to look in"
    );
    assert!(
        o.before.file_leaks.is_empty(),
        "files of the primary: {:?}",
        o.before.file_leaks
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// Show
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn show_delivers_the_picture_to_the_asking_connection_and_no_other() {
    let o = scenario().await;
    // The asker: a `visual_data` that holds the picture (so the search is known to work).
    match &o.answer {
        ServerMsg::VisualData {
            host,
            tag,
            visual_id,
            data,
            ..
        } => {
            assert_eq!(host.as_deref(), Some(HOST));
            assert_eq!(tag, TAG);
            assert_eq!(visual_id, &o.visual_id);
            assert_eq!(
                STANDARD.decode(data).unwrap().len(),
                o.stored_len,
                "the delivered bytes are what the store held"
            );
        }
        other => panic!("expected the picture, got {other:?}"),
    }
    assert!(
        o.after
            .phone
            .iter()
            .any(|f| o.needles.b64.iter().any(|w| f.contains(w))),
        "the asker's frames hold the picture's base64"
    );
    // Nobody else: no visual frame of any kind, and no byte of the picture.
    for (what, frames) in [
        ("the second phone", &o.after.phone2),
        ("the primary's Mac app", &o.after.mac),
        ("a TCP peer", &o.after.tcp),
        ("a plain local peer", &o.after.plain),
    ] {
        let visual: Vec<&String> = frames
            .iter()
            .filter(|f| f.contains("\"visual_data\"") || f.contains("\"visual_unavailable\""))
            .collect();
        assert!(
            visual.is_empty(),
            "{what} was sent an answer to a Show: {visual:?}"
        );
        assert_no_leaks(what, o.needles.leaks(frames));
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// after Show
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn after_show_the_primary_keeps_no_byte_and_no_name_of_the_picture() {
    let o = scenario().await;
    assert_no_leaks(
        "the primary's broadcast channel",
        o.needles.leaks(&o.after.broadcast),
    );
    assert_no_leaks("the primary's replay rings", o.needles.leaks(&o.after.ring));
    assert!(
        o.after.file_leaks.is_empty(),
        "files of the primary hold the picture or its name: {:?}",
        o.after.file_leaks
    );
    assert!(
        !o.needles.in_text(&o.after.activity),
        "the device activity log: {}",
        o.after.activity
    );
}

#[tokio::test]
async fn after_show_the_log_has_one_shown_line_and_it_names_no_byte_and_no_file() {
    let o = scenario().await;
    assert_no_leaks("the captured log", o.after.log_leaks.clone());
    let logs = captured_logs();
    let shown: Vec<&str> = logs
        .lines()
        .filter(|l| l.contains("visual shown") && l.contains(&o.visual_id))
        .collect();
    assert_eq!(shown.len(), 1, "{shown:#?}");
    for needed in [HOST, TAG, &format!("bytes={}", o.stored_len)] {
        assert!(
            shown[0].contains(needed),
            "{needed:?} missing from {}",
            shown[0]
        );
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// the satellite keeps a picture and a line of numbers, never a name or the words
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn the_satellites_store_holds_no_file_name_path_title_or_description() {
    let mut w = World::new().await;
    let offered = w.offer().await;
    let needles = Needles::new(&w.tree.canary, &offered.stored);
    let title = offered.result["title"].as_str().unwrap().to_string();
    let description = offered.result["description"].as_str().unwrap().to_string();
    let dir = w.sat.store.dir().to_path_buf();
    let mut files = Vec::new();
    files_under(&dir, &mut files);
    assert!(files.len() >= 2, "a picture and an index: {files:?}");
    for f in &files {
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        assert!(!name.contains(&w.tree.canary), "{name}");
        let text = String::from_utf8_lossy(&std::fs::read(f).unwrap()).to_string();
        // The picture's own bytes are there, of course; only the index is text.
        if name == "index.jsonl" {
            for secret in [
                needles.canary.as_str(),
                title.as_str(),
                description.as_str(),
            ] {
                assert!(!text.contains(secret), "the index holds {secret:?}: {text}");
            }
            assert!(text.contains(&offered.visual_id));
        }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// a work satellite
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_work_satellites_picture_is_refused_and_nothing_about_one_reaches_the_primary() {
    install_log_capture();
    let mut w = World::with(Opts {
        with_work: true,
        ..Opts::default()
    })
    .await;
    let mut rx = w.primary.server.tx.subscribe();
    let mut tcp = w.primary.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;
    let mut work = w.work.take().expect("a work satellite");

    // 1. The tool is refused on a work Mac, and stores nothing.
    let resp = show_picture(&work.tool, &w.args(), Some(TAG)).await;
    assert_eq!(resp["ok"], json!(false), "{resp}");
    assert_eq!(resp["error"], json!("work_mac"), "{resp}");
    let mut held = Vec::new();
    files_under(work.sat.store.dir(), &mut held);
    assert!(
        held.iter()
            .all(|f| f.file_name().is_some_and(|n| n == "index.jsonl")),
        "nothing stored on a work Mac: {held:?}"
    );

    // 2. A session that says otherwise anyway (a transcript no real tool wrote):
    //    the words of the offer are unique to this run.
    let marker = canary();
    let forged_id = "v_AAAAAAAAAAAAAAAAAAAAAA";
    let result = json!({
        "ok": true, "visual_id": forged_id, "width": 48, "height": 48, "bytes": 900,
        "media_type": "image/png",
        "expires_at": (Utc::now() + chrono::Duration::hours(24)).to_rfc3339_opts(SecondsFormat::Secs, true),
        "message": "Offered.", "title": format!("{marker}-title"),
        "description": format!("{marker}-description"),
    });
    let lines = offer_lines("toolu_work1", &w.tree.file, &result);
    replay(&work.sat, &mut work.driver, TAG, "forged-offer", &lines).await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    w.primary.server.broadcast(ServerMsg::Pong);

    // 3. Nothing the primary sent or wrote mentions a visual.
    let mut seen: Vec<(&str, Vec<String>)> = vec![
        ("the primary's broadcast channel", drain(&mut rx)),
        ("the primary's replay rings", ring_frames(&w.primary.server)),
        ("the first phone", frames_of(&mut w.phone.conn).await),
        ("the second phone", frames_of(&mut w.phone2.conn).await),
        ("the primary's Mac app", frames_of(&mut w.mac).await),
        ("a TCP peer", frames_of(&mut tcp).await),
    ];
    let mut files = Vec::new();
    files_under(w.primary.tmp.path(), &mut files);
    seen.push((
        "the primary's files",
        files
            .iter()
            .map(|p| String::from_utf8_lossy(&std::fs::read(p).unwrap_or_default()).to_string())
            .collect(),
    ));
    seen.push((
        "the captured log",
        captured_logs().lines().map(str::to_string).collect(),
    ));
    for (what, frames) in &seen {
        for needle in [
            forged_id,
            marker.as_str(),
            "\"note_kind\":\"visual\"",
            "Picture shown to devices",
            "\"visual_data\"",
        ] {
            let hits: Vec<String> = frames
                .iter()
                .filter(|f| f.contains(needle))
                .map(|f| f.chars().take(300).collect())
                .collect();
            assert!(hits.is_empty(), "{what} mentions {needle:?}: {hits:#?}");
        }
    }

    // 4. A phone's Show naming the work host is not allowed.
    let reason = show_reason(&mut w.phone.conn, Some(WORK_HOST), TAG, forged_id).await;
    assert_eq!(reason, VisualUnavailableReason::NotAllowed);
}

// ═════════════════════════════════════════════════════════════════════════════
// the devices that are not an iPhone or an iPad
// ═════════════════════════════════════════════════════════════════════════════

/// Every needle a non-phone device must never be sent about an offer.
fn offer_words(w: &World, offered: &Offered) -> Vec<String> {
    vec![
        offered.visual_id.clone(),
        offered.result["title"].as_str().unwrap().to_string(),
        offered.result["description"].as_str().unwrap().to_string(),
        "\"visual\":".to_string(),
        "Picture shown to devices".to_string(),
        "\"note_kind\":\"visual\"".to_string(),
        w.tree.canary.clone(),
    ]
}

/// Frames of `conn` (the raw JSON) that hold any of `words`.
fn mentions<'a>(conn: &'a Conn, words: &[String]) -> Vec<&'a String> {
    conn.raw
        .iter()
        .filter(|f| words.iter().any(|w| f.contains(w.as_str())))
        .collect()
}

/// A Watch speaks HTTP only and an Unknown kind may be listed and revoked and
/// nothing else: neither is admitted to the WebSocket, so neither is ever sent a
/// conversation. (The write-side guard, `visual_relay::for_device_kind`, which would
/// strip an offer from the frames of such a connection, is unit tested there.)
#[tokio::test]
async fn a_watch_and_an_unknown_kind_hold_no_conversation_and_are_sent_no_offer() {
    let mut w = World::new().await;
    let offered = w.offer_stored("offer").await;
    let words = offer_words(&w, &offered);
    // The control: a phone on the same focus was offered the picture.
    w.phone.conn.sync().await;
    assert!(
        blocks_in(&decoded(&w.phone.conn.raw))
            .iter()
            .any(visual_note),
        "the control phone was offered the picture"
    );

    for kind in [DeviceKind::Watch, DeviceKind::Unknown] {
        let r = w
            .primary
            .registry
            .redeem("Other device", kind, None, None)
            .expect("a device record");
        let mut conn = w.primary.device_raw(&r.token).await;
        conn.send(&Conn::hello(&[], false)).await;
        let code = conn.expect_close_within(Duration::from_secs(5)).await;
        assert_eq!(
            code,
            Some(CLOSE_UNAUTHORIZED),
            "{kind:?} is not a WebSocket device"
        );
        let frames = decoded(&conn.raw);
        assert!(
            frames.iter().all(|m| snapshot_turns(m).is_none()),
            "{kind:?} was sent a conversation: {frames:?}"
        );
        let leaked = mentions(&conn, &words);
        assert!(leaked.is_empty(), "{kind:?}: {leaked:#?}");
    }
}

#[tokio::test]
async fn the_watch_http_payload_never_carries_the_offer() {
    let mut w = World::new().await;
    let offered = w.offer_stored("offer").await;
    let words = offer_words(&w, &offered);
    w.phone.conn.sync().await;
    assert!(
        blocks_in(&decoded(&w.phone.conn.raw))
            .iter()
            .any(visual_note),
        "the control phone was offered the picture"
    );

    let wrist = watch::mint_watch(&w.primary, "Wrist");
    let snapshot = watch::http_snapshot(w.primary.ws_port, &wrist.token).await;
    assert_eq!(snapshot.status, 200, "{}", snapshot.text());
    let attach = watch::exchange(
        w.primary.ws_port,
        &watch::post(
            "/v1/watch/attach",
            Some(&wrist.token),
            &json!({"host": HOST, "tag": TAG}).to_string(),
        ),
    )
    .await;
    for (what, text) in [
        ("the snapshot", snapshot.text()),
        ("the attach", attach.text()),
    ] {
        for word in &words {
            assert!(
                !text.contains(word.as_str()),
                "{what} holds {word:?}: {text}"
            );
        }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// no approval card asked for: the path stays on the Mac
// ═════════════════════════════════════════════════════════════════════════════

/// The satellite's own Mac app: it holds approval requests and shows them.
struct SatApp {
    stream: UnixStream,
    inbox: Vec<ServerMsg>,
}

impl SatApp {
    async fn connect(socket: &Path) -> SatApp {
        let stream = UnixStream::connect(socket).await.expect("unix connect");
        let mut app = SatApp {
            stream,
            inbox: vec![],
        };
        app.send(&Conn::hello(&[], true)).await;
        app.next_matching("the Welcome", |m| matches!(m, ServerMsg::Welcome { .. }))
            .await;
        app.send(&ClientMsg::Subscribe {
            topics: vec![Topic::Devices, Topic::Decision],
            renders_decisions: false,
            renders_approvals: true,
            capabilities: vec![],
            operator_nonce: None,
            resume: Default::default(),
            seq_epoch: None,
        })
        .await;
        app.send(&ClientMsg::Ping).await;
        app.next_matching("the Pong", |m| matches!(m, ServerMsg::Pong))
            .await;
        app
    }

    async fn send(&mut self, msg: &ClientMsg) {
        write_frame(
            &mut self.stream,
            serde_json::to_string(msg).unwrap().as_bytes(),
        )
        .await
        .expect("write frame");
    }

    async fn next_matching(&mut self, what: &str, pred: impl Fn(&ServerMsg) -> bool) -> ServerMsg {
        loop {
            if let Some(i) = self.inbox.iter().position(&pred) {
                return self.inbox.remove(i);
            }
            let bytes = tokio::time::timeout(Duration::from_secs(10), read_frame(&mut self.stream))
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
                .unwrap_or_else(|e| panic!("the socket closed waiting for {what}: {e}"));
            let text = String::from_utf8(bytes).expect("utf8 frame");
            self.inbox.push(
                serde_json::from_str(&text)
                    .unwrap_or_else(|e| panic!("an undecodable frame ({e}): {text}")),
            );
        }
    }
}

/// A fixture the fake CLI replays: the CLI asks permission for the picture tool.
fn write_picture_permission_fixture(fake_dir: &Path, name: &str, input: Value) {
    let tool_use_id = format!("toolu_{name}");
    let fixture = json!({
        "description": "visuals test",
        "tool_uses": [{ "id": tool_use_id, "name": TOOL, "input": input }],
        "requests": [{ "request": {
            "subtype": "can_use_tool",
            "tool_name": TOOL,
            "display_name": TOOL,
            "input": input,
            "description": "d",
            "decision_reason_type": "rule",
            "tool_use_id": tool_use_id,
        }}],
    });
    std::fs::write(
        fake_dir.join("fixtures").join(format!("{name}.json")),
        serde_json::to_string(&fixture).unwrap(),
    )
    .unwrap();
}

#[tokio::test]
async fn with_no_approval_card_asked_for_no_device_is_sent_the_path_of_a_pictures_permission_prompt(
) {
    install_log_capture();
    let mut w = World::with(Opts {
        approvals: true,
        ..Opts::default()
    })
    .await;
    let mut tcp = w.primary.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;
    let mut rx = w.primary.server.tx.subscribe();
    let mut app = SatApp::connect(&w.sat.socket).await;

    // The CLI asks permission for the picture tool; the call's input holds the path.
    write_picture_permission_fixture(&w.fake, "pic_card", w.args());
    say(&w.sat, TAG, "please FIXTURE:pic_card");

    // The Mac that hosts the session is shown the request, path and all: the
    // search is known to work.
    let held = app
        .next_matching("the held permission request", |m| {
            matches!(m, ServerMsg::ApprovalRequest { .. })
        })
        .await;
    let shown = serde_json::to_string(&held).unwrap();
    assert!(
        shown.contains(&w.tree.canary),
        "the Mac's own card shows the path: {shown}"
    );

    // Everything every device and the primary's Mac app were sent since.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    w.primary.server.broadcast(ServerMsg::Pong);
    let needles = Needles {
        canary: w.tree.canary.clone(),
        raw: vec![],
        b64: vec![],
    };
    let mut all: Vec<(&str, Vec<String>)> = vec![
        ("the first phone", frames_of(&mut w.phone.conn).await),
        ("the second phone", frames_of(&mut w.phone2.conn).await),
        ("the primary's Mac app", frames_of(&mut w.mac).await),
        ("a TCP peer", frames_of(&mut tcp).await),
        ("the primary's broadcast channel", drain(&mut rx)),
        ("the primary's replay rings", ring_frames(&w.primary.server)),
    ];
    all.push((
        "the captured log",
        captured_logs().lines().map(str::to_string).collect(),
    ));
    for (what, frames) in &all {
        assert_no_leaks(what, needles.leaks(frames));
    }
    assert!(
        needles.leaking_files(w.primary.tmp.path()).is_empty(),
        "a file of the primary holds the path"
    );
    // No device was sent a card at all.
    for (what, frames) in &all[..4] {
        assert!(
            !frames
                .iter()
                .any(|f| f.contains("\"session_approval_card\"")),
            "{what} was sent an approval card it never asked for"
        );
    }
}
