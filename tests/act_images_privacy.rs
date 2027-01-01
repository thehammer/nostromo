//! The privacy proof of **pictures from a paired Act device**: a picture's
//! bytes reach the hosting Mac's staged file and the session's CLI, and
//! nothing else (`docs/device-act-images.md`, "Privacy").
//!
//! One send carries a PNG whose `tEXt` chunk holds a canary assembled at run
//! time (so the literal is not in this source). Each channel is searched for
//! the raw canary AND for a 40-character window taken from the middle of the
//! picture's base64 (what the wire, a log line or a frame would carry).
//!
//! ALLOWED, and checked to hold it (so the search is known to work): the
//! satellite's staged file (the raw canary) and the session's CLI stdin frame
//! (the base64 window).
//!
//! FORBIDDEN, one `#[test]` each so a failure names the leak:
//!
//! * a TRACE capture of every log line on the primary (a primary with a
//!   hand-written satellite, so no other daemon logs in that scenario), and
//!   the same on a satellite (a real satellite behind a hand-written primary);
//! * the primary's broadcast channel, and the satellite's;
//! * another paired device attached to the same focus (routed attach frames);
//! * the sending phone's own attach: its turn frames carry `image_count` only;
//! * a TCP peer of the primary; a plain local peer on the primary and on the
//!   satellite;
//! * every uplink frame the satellite sent (each `publish` included), and the
//!   frames it replayed from its uplink cache after a reconnect;
//! * the primary's retained and resume buffers (every topic's replay ring,
//!   full and network views, and a fresh subscriber's snapshot);
//! * the Device activity log on both hosts;
//! * the approvals audit;
//! * the conversation store, the notes ledger and every other file the two
//!   daemons wrote;
//! * the push engine's input (the primary's broadcast and retained frames,
//!   fed to a real `PushEngine`);
//! * the `session_queue` snapshot the Mac's app watches.
//!
//! What the primary keeps of a forwarded action (`ActOutstanding`, the
//! refused-approve store) is private to the router: it is covered by unit tests
//! in `src/ipc/act/primary.rs` (`refused_cap_tests`) and
//! `src/ipc/act/primary_tests.rs` (`pictures`).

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

include!("support/act_images_world.rs");

use nostromo::ipc::act::AcceptedDevice;
use nostromo::ipc::seq::Replay;
use tokio::sync::broadcast::error::TryRecvError;

const TAG: &str = "cody-1";

/// The canary: unique per scenario, not in this file's text.
fn make_canary() -> String {
    ["pic", "canary-", &uuid::Uuid::new_v4().simple().to_string()].concat()
}

/// The picture a scenario sends, and what each channel is searched for.
struct Secret {
    canary: String,
    pic: Pic,
    /// 40 characters from the middle of the picture's base64.
    window: String,
}

impl Secret {
    fn new() -> Secret {
        let canary = make_canary();
        let pic = Pic::new("image/png", "app_screen", png_with_text(&canary));
        let b64 = pic.b64();
        let mid = b64.len() / 2;
        let window = b64[mid - 20..mid + 20].to_string();
        assert!(
            !b64.contains(&canary),
            "the canary is not readable in base64"
        );
        Secret {
            canary,
            pic,
            window,
        }
    }

    /// The frames (or lines) that hold the canary or the window, shortened.
    fn leaks<'a>(&self, frames: impl IntoIterator<Item = &'a String>) -> Vec<String> {
        frames
            .into_iter()
            .filter(|f| self.holds(f))
            .map(|f| f.chars().take(300).collect())
            .collect()
    }

    fn holds(&self, text: &str) -> bool {
        text.contains(&self.canary) || text.contains(&self.window)
    }
}

fn json_of(frames: Vec<ServerMsg>) -> Vec<String> {
    frames
        .iter()
        .map(|m| serde_json::to_string(m).unwrap())
        .collect()
}

/// Everything a connection was sent, as the daemon wrote it.
async fn frames_of(c: &mut Conn) -> Vec<String> {
    c.sync().await;
    c.take_all();
    c.raw.clone()
}

fn drain(rx: &mut tokio::sync::broadcast::Receiver<ServerMsg>) -> Vec<String> {
    let mut out = Vec::new();
    loop {
        match rx.try_recv() {
            Ok(m) => out.push(serde_json::to_string(&m).unwrap()),
            Err(TryRecvError::Lagged(_)) => continue,
            Err(_) => return out,
        }
    }
}

/// Every file under `dir` (recursively).
fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.is_dir() {
            files_under(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn file_holds(secret: &Secret, path: &Path) -> bool {
    std::fs::read(path)
        .map(|b| secret.holds(&String::from_utf8_lossy(&b)))
        .unwrap_or(false)
}

/// The phone's routed attach to `tag` on `host` (the focus list first, as the
/// app does).
async fn attach_routed(c: &mut Conn, host: &str, tag: &str) {
    c.send(&ClientMsg::FocusList {
        host: Some(host.into()),
    })
    .await;
    c.next_matching("the focus list", |m| {
        matches!(m, ServerMsg::FocusListResp { .. })
    })
    .await;
    c.send(&ClientMsg::SessionAttach {
        tag: tag.into(),
        host: Some(host.into()),
        approval_cards: false,
    })
    .await;
    c.next_matching("the transcript snapshot", |m| {
        matches!(m, ServerMsg::SessionTurns { .. })
    })
    .await;
}

/// Every frame a topic's replay ring holds, in both views.
fn ring_frames(server: &nostromo::ipc::server::Server) -> Vec<String> {
    let seq = server.seq();
    let mut out = Vec::new();
    for topic in seq.latest_all().keys() {
        for network in [false, true] {
            if let Replay::Messages(stamped) = seq.replay(topic, 0, network) {
                out.extend(
                    stamped
                        .iter()
                        .map(|s| serde_json::to_string(&s.msg).unwrap()),
                );
            }
        }
    }
    out
}

// ═════════════════════════════════════════════════════════════════════════════
// the whole path: a real primary, a real satellite, every observer attached
// ═════════════════════════════════════════════════════════════════════════════

struct Observed {
    secret: Secret,
    /// The sending phone's routed attach.
    phone: Vec<String>,
    /// The `image_count` of every turn the phone was shown start.
    phone_turn_counts: Vec<u32>,
    /// Another paired device attached to the same focus.
    other_device: Vec<String>,
    tcp: Vec<String>,
    plain_primary: Vec<String>,
    plain_sat: Vec<String>,
    primary_broadcast: Vec<String>,
    sat_broadcast: Vec<String>,
    /// The primary's replay rings and a fresh subscriber's snapshot.
    primary_retained: Vec<String>,
    sat_retained: Vec<String>,
    /// The `session_queue` frames the Mac's app was sent.
    queue: Vec<String>,
    /// The queue's entry for the picture message, as the app saw it.
    queue_image_counts: Vec<u32>,
    sat_activity: String,
    primary_activity: String,
    /// Files under the approvals directory, and every other file the daemons
    /// wrote (staged pictures and the fake CLI's own logs aside): how many were
    /// read, and those that held the picture (read before the world ends).
    approvals_files: usize,
    approvals_leaks: Vec<PathBuf>,
    other_files: usize,
    other_leaks: Vec<PathBuf>,
    /// The allowed holders: each staged file, and whether it holds the canary.
    staged: Vec<(PathBuf, bool)>,
    cli_frames: Vec<String>,
    /// The push engine's state directory after it was fed every input frame.
    push_files: Vec<PathBuf>,
    push_dir: tempfile::TempDir,
}

async fn scenario() -> Observed {
    let secret = Secret::new();
    let mut w = World::new(true).await;
    let fake = spawn_fake_session(&w.sat, TAG);
    open_registry(&w.sat, &[(TAG, "/code/blog")]);
    let mut primary_rx = w.primary.server.tx.subscribe();
    let mut sat_rx = w.sat.server.tx.subscribe();

    let mut other = Phone::new(&w.primary, "Watch iPad").await;
    attach_routed(&mut other.conn, "sat", TAG).await;
    attach_routed(&mut w.phone.conn, "sat", TAG).await;
    let mut tcp = w.primary.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;
    let mut plain_primary = w.primary.unix(vec![], false).await;
    let mut plain_sat = w.attach(TAG).await;
    let mut driver = w.attach(TAG).await;
    w.app.watch_queue(TAG).await;
    w.app.inbox.clear();

    // The picture queues behind a held turn (so the queue view is shown it),
    // then is delivered.
    let hold = w.sat.tmp.path().join("hold");
    driver
        .send(&typed(TAG, &format!("hold HOLD:{}", hold.display())))
        .await;
    Rig::wait_until("the CLI to read the holding message", || {
        user_frames(&fake).len() == 1
    })
    .await;
    let send = w.pics_msg(TAG, "this is what I see", std::slice::from_ref(&secret.pic));
    let id = w.fire_pics(&send).await;
    w.phone.until(&id, ActState::Queued).await;
    let queued = w
        .app
        .queue_until("the picture message queued", |e| {
            e.iter().any(|x| x.kind == QueueEntryKindWire::Device)
        })
        .await;
    let mut queue_frames = vec![serde_json::to_string(&queued).unwrap()];
    std::fs::write(&hold, "").unwrap();
    assert_eq!(
        w.phone.until(&id, ActState::Delivered).await.last(),
        Some(&(ActState::Delivered, None))
    );
    Rig::wait_until("the CLI to read the picture", || {
        user_frames(&fake).len() == 2
    })
    .await;
    // Everything else gets a moment to (wrongly) arrive.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    w.sat.server.broadcast(ServerMsg::Pong);
    w.primary.server.broadcast(ServerMsg::Pong);

    let phone = frames_of(&mut w.phone.conn).await;
    let phone_turn_counts = phone
        .iter()
        .filter_map(|f| serde_json::from_str::<ServerMsg>(f).ok())
        .filter_map(|m| started(&m))
        .map(|t| t.image_count)
        .collect();
    let other_device = frames_of(&mut other.conn).await;
    let tcp_frames = frames_of(&mut tcp).await;
    let plain_primary_frames = frames_of(&mut plain_primary).await;
    let plain_sat_frames = frames_of(&mut plain_sat).await;
    let primary_broadcast = drain(&mut primary_rx);
    let sat_broadcast = drain(&mut sat_rx);

    let mut primary_retained = ring_frames(&w.primary.server);
    let mut fresh = w.primary.unix(vec![], false).await;
    primary_retained.extend(frames_of(&mut fresh).await);
    let mut sat_retained = ring_frames(&w.sat.server);
    let mut fresh_sat = Rig::unix_at(&w.sat.socket, vec![]).await;
    sat_retained.extend(frames_of(&mut fresh_sat).await);

    w.app.send(&ClientMsg::Ping).await;
    w.app
        .next_matching("the Pong", |m| matches!(m, ServerMsg::Pong))
        .await;
    let app_frames = std::mem::take(&mut w.app.inbox);
    let queue_image_counts = queued
        .iter()
        .filter(|e| e.kind == QueueEntryKindWire::Device)
        .map(|e| e.image_count)
        .collect();
    queue_frames.extend(json_of(
        app_frames
            .into_iter()
            .filter(|m| {
                matches!(
                    m,
                    ServerMsg::SessionQueue { .. }
                        | ServerMsg::SessionQueueResult { .. }
                        | ServerMsg::SessionQueueReturned { .. }
                )
            })
            .collect(),
    ));
    let queue = queue_frames;

    // Files: the staged pictures and the fake CLI's own logs are the allowed
    // holders; the approvals directory is looked at on its own.
    let mut all = Vec::new();
    files_under(w.primary.tmp.path(), &mut all);
    files_under(w.sat.tmp.path(), &mut all);
    let approvals = w.primary.tmp.path().join("approvals");
    let staged_dir = w.images_dir();
    let is_fake_cli = |p: &Path| {
        p.components()
            .any(|c| c.as_os_str().to_string_lossy().starts_with("fake-"))
    };
    let staged_files: Vec<(PathBuf, bool)> = staged(&staged_dir)
        .into_iter()
        .map(|p| {
            let holds = std::fs::read(&p)
                .map(|b| String::from_utf8_lossy(&b).contains(&secret.canary))
                .expect("the staged file is readable");
            (p, holds)
        })
        .collect();
    let approvals_files: Vec<PathBuf> = all
        .iter()
        .filter(|p| p.starts_with(&approvals))
        .cloned()
        .collect();
    let activity = [sat_log(&w.sat), primary_log(&w.primary)];
    let other_files: Vec<PathBuf> = all
        .iter()
        .filter(|p| {
            !p.starts_with(&approvals)
                && !p.starts_with(&staged_dir)
                && !is_fake_cli(p)
                && !activity.contains(p)
        })
        .cloned()
        .collect();
    assert!(
        !other_files.is_empty(),
        "the daemons wrote files to look in (the sessions store at least)"
    );
    let approvals_leaks: Vec<PathBuf> = approvals_files
        .iter()
        .filter(|p| file_holds(&secret, p))
        .cloned()
        .collect();
    let other_leaks: Vec<PathBuf> = other_files
        .iter()
        .filter(|p| file_holds(&secret, p))
        .cloned()
        .collect();
    let cli_frames = user_frames(&fake).iter().map(|f| f.to_string()).collect();

    // The push engine's input is the primary's broadcast channel and its
    // retained frames: feed it all of them.
    let push_dir = tempfile::tempdir().unwrap();
    let cfg = nostromo::config::PushConfig {
        state_dir: Some(push_dir.path().join("push")),
        ..Default::default()
    };
    let engine = nostromo::push::PushEngine::with_sender(
        Arc::new(move || cfg.clone()),
        "local".into(),
        None,
        Arc::new(nostromo::push::transport::RecordingTransport::new()),
        nostromo::push::SenderInfo::default(),
    )
    .expect("an enabled engine");
    for frame in primary_broadcast.iter().chain(primary_retained.iter()) {
        if let Ok(msg) = serde_json::from_str::<ServerMsg>(frame) {
            engine.ingest(msg, chrono::Utc::now());
        }
    }
    let mut push_files = Vec::new();
    files_under(push_dir.path(), &mut push_files);

    Observed {
        secret,
        phone,
        phone_turn_counts,
        other_device,
        tcp: tcp_frames,
        plain_primary: plain_primary_frames,
        plain_sat: plain_sat_frames,
        primary_broadcast,
        sat_broadcast,
        primary_retained,
        sat_retained,
        queue,
        queue_image_counts,
        sat_activity: raw_log(&sat_log(&w.sat)),
        primary_activity: raw_log(&primary_log(&w.primary)),
        approvals_files: approvals_files.len(),
        approvals_leaks,
        other_files: other_files.len(),
        other_leaks,
        staged: staged_files,
        cli_frames,
        push_files,
        push_dir,
    }
}

// ── the allowed holders ───────────────────────────────────────────────────────

#[tokio::test]
async fn the_staged_file_and_the_sessions_cli_frame_hold_the_picture() {
    let o = scenario().await;
    assert_eq!(o.staged.len(), 1, "{:?}", o.staged);
    assert!(
        o.staged[0].1,
        "the staged file is the picture, canary and all"
    );
    assert!(
        o.cli_frames.iter().any(|f| f.contains(&o.secret.window)),
        "the session's CLI read the picture's base64"
    );
}

// ── devices and peers ─────────────────────────────────────────────────────────

#[tokio::test]
async fn the_sending_phone_is_shown_only_a_picture_count() {
    let o = scenario().await;
    assert!(
        o.secret.leaks(&o.phone).is_empty(),
        "{:#?}",
        o.secret.leaks(&o.phone)
    );
    assert!(
        o.phone_turn_counts.contains(&1),
        "the turn says it answers one picture: {:?}",
        o.phone_turn_counts
    );
}

#[tokio::test]
async fn another_paired_device_on_the_same_focus_is_never_sent_the_picture() {
    let o = scenario().await;
    assert!(
        o.secret.leaks(&o.other_device).is_empty(),
        "{:#?}",
        o.secret.leaks(&o.other_device)
    );
}

#[tokio::test]
async fn a_tcp_peer_is_never_sent_the_picture() {
    let o = scenario().await;
    assert!(
        o.secret.leaks(&o.tcp).is_empty(),
        "{:#?}",
        o.secret.leaks(&o.tcp)
    );
}

#[tokio::test]
async fn a_plain_local_peer_on_either_host_is_never_sent_the_picture() {
    let o = scenario().await;
    for (what, frames) in [
        ("on the primary", &o.plain_primary),
        ("on the satellite", &o.plain_sat),
    ] {
        assert!(
            o.secret.leaks(frames).is_empty(),
            "{what}: {:#?}",
            o.secret.leaks(frames)
        );
    }
}

// ── the daemons' own channels and buffers ────────────────────────────────────

#[tokio::test]
async fn neither_broadcast_channel_carries_the_picture() {
    let o = scenario().await;
    for (what, frames) in [
        ("the primary's", &o.primary_broadcast),
        ("the satellite's", &o.sat_broadcast),
    ] {
        assert!(
            o.secret.leaks(frames).is_empty(),
            "{what} broadcast channel: {:#?}",
            o.secret.leaks(frames)
        );
    }
}

#[tokio::test]
async fn no_retained_or_resume_buffer_holds_the_picture() {
    let o = scenario().await;
    assert!(!o.primary_retained.is_empty());
    for (what, frames) in [
        ("the primary's", &o.primary_retained),
        ("the satellite's", &o.sat_retained),
    ] {
        assert!(
            o.secret.leaks(frames).is_empty(),
            "{what} rings or snapshot: {:#?}",
            o.secret.leaks(frames)
        );
    }
}

#[tokio::test]
async fn the_push_engines_input_never_holds_the_picture() {
    let o = scenario().await;
    let input: Vec<&String> = o
        .primary_broadcast
        .iter()
        .chain(o.primary_retained.iter())
        .collect();
    assert!(o.secret.leaks(input).is_empty());
    for path in &o.push_files {
        assert!(!file_holds(&o.secret, path), "{}", path.display());
    }
}

#[tokio::test]
async fn the_session_queue_snapshot_carries_a_count_never_the_picture() {
    let o = scenario().await;
    assert!(
        o.queue_image_counts.contains(&1),
        "the app saw the queued picture message: {:?}",
        o.queue_image_counts
    );
    assert!(
        o.secret.leaks(&o.queue).is_empty(),
        "{:#?}",
        o.secret.leaks(&o.queue)
    );
}

// ── what the daemons wrote ────────────────────────────────────────────────────

#[tokio::test]
async fn the_device_activity_logs_never_hold_the_picture() {
    let o = scenario().await;
    assert!(!o.sat_activity.is_empty());
    assert!(!o.secret.holds(&o.sat_activity), "the satellite's log");
    assert!(!o.secret.holds(&o.primary_activity), "the primary's log");
    let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(&o.secret.pic.bytes));
    assert!(!o.sat_activity.contains(&digest));
    assert!(!o.primary_activity.contains(&digest));
}

#[tokio::test]
async fn the_approvals_audit_never_holds_the_picture() {
    let o = scenario().await;
    assert!(
        o.approvals_leaks.is_empty(),
        "{} files read: {:#?}",
        o.approvals_files,
        o.approvals_leaks
    );
}

#[tokio::test]
async fn the_conversation_store_the_notes_ledger_and_every_other_file_never_hold_the_picture() {
    let o = scenario().await;
    assert!(o.other_files > 0);
    assert!(
        o.other_leaks.is_empty(),
        "{} files read; holding the picture: {:#?}",
        o.other_files,
        o.other_leaks
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// the primary alone: every log line it writes
// ═════════════════════════════════════════════════════════════════════════════

/// A real primary, a paired phone on Act, and a hand-written satellite that
/// accepts the phone and answers for the host: the only daemon in the
/// scenario is the primary, so whatever the capture holds of this picture,
/// the primary logged.
#[tokio::test]
async fn no_log_line_of_the_primary_holds_the_picture() {
    let secret = Secret::new();
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut sat = raw_sat(&primary, "sat", Egress::Personal).await;
    let mut phone = Phone::new(&primary, "Rivera iPhone").await;
    let key = DeviceKey::new();
    grant_act(&mut admin, &mut phone, &key).await;
    sat.send(&UplinkFrame::Client {
        msg: ClientMsg::DeviceAcceptancesReport {
            accepted: vec![AcceptedDevice {
                device_id: phone.id.clone(),
                key_id: key.key_id(),
            }],
        },
    })
    .await;
    phone
        .state("the host accepting", |s| s.hosts == ["sat"])
        .await;
    let signer = Signer::new(&key, &phone.id);

    // Forwarded: the satellite socket is sent the picture as it came.
    let send = signer.pics(
        "sat",
        TAG,
        "look",
        std::slice::from_ref(&secret.pic),
        real_now_ms(),
    );
    phone.conn.send_text(send.text()).await;
    let act = sat
        .next("the forwarded action", |f| f["uplink"] == "act")
        .await;
    assert!(
        act.to_string().contains(&secret.window),
        "the frame went on as it came"
    );
    let reply = |state| UplinkFrame::ActReply {
        msg: ServerMsg::DeviceActResult {
            action_id: send.action_id.clone(),
            host: "sat".into(),
            state,
            reason: None,
            at_ms: real_now_ms(),
            server_time_ms: real_now_ms(),
            by: None,
            choice: None,
            revision: None,
            run_id: None,
            tag: None,
        },
    };
    sat.send(&reply(ActState::Received)).await;
    sat.send(&reply(ActState::Delivered)).await;
    assert_eq!(
        phone.story(&send.action_id).await,
        vec![(ActState::Received, None), (ActState::Delivered, None)]
    );
    // Sent again (forwarded again), and refused ones: their log lines too.
    phone.conn.send_text(send.text()).await;
    sat.next("the forwarded action again", |f| f["uplink"] == "act")
        .await;
    let mut unreadable = secret.pic.clone();
    unreadable.media_type = "image/jpeg";
    for refused_send in [
        signer.pics(
            "sat",
            TAG,
            "look",
            std::slice::from_ref(&unreadable),
            real_now_ms(),
        ),
        signer.pics(
            "sat",
            TAG,
            "look",
            &vec![secret.pic.clone(); 4],
            real_now_ms(),
        ),
        signer
            .pics(
                "sat",
                TAG,
                "look",
                std::slice::from_ref(&secret.pic),
                real_now_ms(),
            )
            .with_pics(&[Pic::png("photo")]),
    ] {
        phone.conn.send_text(refused_send.text()).await;
        let story = phone.story(&refused_send.action_id).await;
        assert_eq!(
            story.last().map(|o| o.0),
            Some(ActState::Refused),
            "{story:?}"
        );
    }
    tokio::time::sleep(Duration::from_millis(300)).await;

    let logs = captured_logs();
    assert!(
        logs.contains(&send.action_id),
        "the capture holds the primary's lines about this send"
    );
    let lines: Vec<String> = logs.lines().map(str::to_owned).collect();
    assert!(
        secret.leaks(&lines).is_empty(),
        "{:#?}",
        secret.leaks(&lines)
    );
    let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(&secret.pic.bytes));
    assert!(
        !logs.contains(&digest),
        "a log line quotes the picture's digest"
    );
    // And its own Device activity log.
    assert!(!secret.holds(&raw_log(&primary_log(&primary))));
}

// ═════════════════════════════════════════════════════════════════════════════
// the satellite alone: its log lines, its uplink and the uplink's replay cache
// ═════════════════════════════════════════════════════════════════════════════

/// A real satellite behind a hand-written primary that records every frame it
/// sends upstream; the picture is queued behind a held turn, delivered, and
/// then the uplink drops and the satellite redials and replays its cache.
struct SatelliteObserved {
    secret: Secret,
    action_id: String,
    upstream_before: Vec<String>,
    replayed: Vec<String>,
    /// Each staged file, and whether it holds the canary (read before the
    /// world ends).
    staged: Vec<(PathBuf, bool)>,
    cli_frames: Vec<String>,
}

/// `uplink/msg.type` of each frame, for a failure message.
fn kinds(frames: &[String]) -> Vec<String> {
    frames
        .iter()
        .filter_map(|f| serde_json::from_str::<Value>(f).ok())
        .map(|v| format!("{}/{}", v["uplink"], v["msg"]["type"]))
        .collect()
}

async fn satellite_scenario() -> SatelliteObserved {
    let secret = Secret::new();
    let fw = FakeWorld::with_session().await;
    let fake_cli = fw.cli.clone().unwrap();
    let mut local = Rig::unix_at(&fw.sat.socket, vec![]).await;
    local
        .send(&ClientMsg::SessionAttach {
            tag: TAG.into(),
            host: None,
            approval_cards: false,
        })
        .await;
    let hold = fw.sat.tmp.path().join("hold");
    local
        .send(&typed(TAG, &format!("hold HOLD:{}", hold.display())))
        .await;
    Rig::wait_until("the CLI to read the holding message", || {
        user_frames(&fake_cli).len() == 1
    })
    .await;
    let send = fw.signer().pics(
        "sat",
        TAG,
        "look",
        std::slice::from_ref(&secret.pic),
        fw.now_ms(),
    );
    fw.fake.send_raw(act_frame_json(&fw.device_id, &send.json));
    let id = send.action_id.clone();
    Rig::wait_until("the picture to queue", || {
        fw.fake
            .replies_about(&id)
            .iter()
            .any(|o| o.0 == ActState::Queued)
    })
    .await;
    std::fs::write(&hold, "").unwrap();
    assert_eq!(
        fw.last_word(&id).await.last(),
        Some(&(ActState::Delivered, None))
    );
    Rig::wait_until("the CLI to read the picture", || {
        user_frames(&fake_cli).len() == 2
    })
    .await;
    // The satellite publishes nothing of its own about the send (its turns
    // and queue go to attached clients, not to the broadcast channel); the
    // primary's view of what a satellite publishes is the full-path
    // scenario's broadcast check. A state frame broadcast here shows the
    // publish path and the replay cache are live and captured.
    fw.sat.server.broadcast(ServerMsg::MotherJobs {
        jobs: vec![],
        host: None,
    });
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let upstream_before: Vec<String> = fw.fake.frames().iter().map(|f| f.to_string()).collect();

    // The uplink drops; the satellite redials and replays its cache.
    fw.fake.kick();
    let hellos = |frames: &[Value]| {
        frames
            .iter()
            .filter(|f| f["msg"]["type"] == "hello")
            .count()
    };
    let start = Instant::now();
    while hellos(&fw.fake.frames()) < 2 {
        assert!(start.elapsed() < Duration::from_secs(15), "no redial");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let all = fw.fake.frames();
    let kicked = all
        .iter()
        .position(|f| f["kicked"] == true)
        .expect("the kick is recorded");
    let replayed: Vec<String> = all[kicked + 1..].iter().map(|f| f.to_string()).collect();
    SatelliteObserved {
        action_id: id,
        upstream_before,
        replayed,
        staged: staged(&fw.images_dir())
            .into_iter()
            .map(|p| {
                let holds = std::fs::read(&p)
                    .map(|b| String::from_utf8_lossy(&b).contains(&secret.canary))
                    .expect("the staged file is readable");
                (p, holds)
            })
            .collect(),
        cli_frames: user_frames(&fake_cli)
            .iter()
            .map(|f| f.to_string())
            .collect(),
        secret,
    }
}

#[tokio::test]
async fn no_log_line_of_the_satellite_holds_the_picture() {
    let o = satellite_scenario().await;
    // The search works here: the allowed holders have it.
    assert!(o.staged.iter().any(|(_, holds)| *holds), "{:?}", o.staged);
    assert!(o.cli_frames.iter().any(|f| f.contains(&o.secret.window)));
    let logs = captured_logs();
    assert!(
        logs.contains("device pictures staged"),
        "the capture holds the satellite's lines"
    );
    let lines: Vec<String> = logs.lines().map(str::to_owned).collect();
    assert!(
        o.secret.leaks(&lines).is_empty(),
        "{:#?}",
        o.secret.leaks(&lines)
    );
    let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(&o.secret.pic.bytes));
    assert!(
        !logs.contains(&digest),
        "a log line quotes the picture's digest"
    );
}

#[tokio::test]
async fn no_uplink_frame_the_satellite_sent_holds_the_picture() {
    let o = satellite_scenario().await;
    assert!(
        o.upstream_before.iter().any(|f| f.contains("\"publish\"")),
        "the satellite published upstream: {:?}",
        kinds(&o.upstream_before)
    );
    assert!(
        o.upstream_before
            .iter()
            .any(|f| f.contains("act_reply") && f.contains(&o.action_id)),
        "and answered the action"
    );
    assert!(
        o.secret.leaks(&o.upstream_before).is_empty(),
        "{:#?}",
        o.secret.leaks(&o.upstream_before)
    );
}

#[tokio::test]
async fn the_uplink_replay_cache_never_holds_the_picture() {
    let o = satellite_scenario().await;
    assert!(
        o.replayed.iter().any(|f| f.contains("\"publish\"")),
        "the satellite replayed its cache: {:?}",
        kinds(&o.replayed)
    );
    assert!(
        o.secret.leaks(&o.replayed).is_empty(),
        "{:#?}",
        o.secret.leaks(&o.replayed)
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// frames that do not decode: serde's error text QUOTES the offending value
// ═════════════════════════════════════════════════════════════════════════════
//
// A frame from a device (or from the primary, on a satellite) can carry a
// picture's base64 or a message's text and still fail to decode: a wrong-typed
// `images`, `text` or `proof`, an unknown `type`, a frame cut off. serde's
// "invalid type: string \"...\"" and "unknown variant `...`" messages repeat
// the value, so a daemon that logs the decode error logs the picture or the
// message. Each frame below carries its own unique secret; none may reach a
// log line, a file, or any peer, on either host.

/// One malformed frame and the secret inside it.
struct Malformed {
    label: &'static str,
    secret: Secret,
    /// The frame's JSON text as it goes on the wire.
    json: String,
    /// The same, as JSON (absent when it is not even JSON).
    value: Option<Value>,
}

/// Where a secret turned up.
#[derive(Debug)]
struct Leak {
    channel: String,
    case: &'static str,
    shown: String,
}

/// Wrong-typed `device_act_send` frames, signed as a real device would.
fn malformed_frames(signer: &Signer<'_>, at_ms: u64) -> Vec<Malformed> {
    // The text a case carries: the canary and the window, so either is found.
    fn said(s: &Secret) -> String {
        format!("{} {}", s.canary, s.window)
    }
    type Break = fn(&Secret, &mut Value);
    let breaks: [(&'static str, Break); 8] = [
        ("images as a list of strings", |s, j| {
            j["images"] = json!([s.pic.b64()]);
        }),
        ("images as one string", |s, j| {
            j["images"] = json!(s.pic.b64());
        }),
        ("a picture whose data is an object", |s, j| {
            j["images"] = json!([{
                "media_type": "image/png", "source": "app_screen",
                "data": {"x": s.pic.b64()},
            }]);
        }),
        ("text as an object", |s, j| {
            j.as_object_mut().unwrap().remove("images");
            j["text"] = json!({ "x": said(s) });
        }),
        ("text as a list", |s, j| {
            j.as_object_mut().unwrap().remove("images");
            j["text"] = json!([said(s)]);
        }),
        ("text beside a proof that is a string", |s, j| {
            j.as_object_mut().unwrap().remove("images");
            j["text"] = json!(said(s));
            j["proof"] = json!(said(s));
        }),
        ("an unknown frame type named after the text", |s, j| {
            j["type"] = json!(format!("device_act_{}", said(s)));
            j["text"] = json!(said(s));
        }),
        (
            "a good picture in a frame with a wrong-typed host",
            |s, j| {
                j["host"] = json!(7);
                j["text"] = json!(said(s));
            },
        ),
    ];
    let mut out = Vec::new();
    for (label, break_it) in breaks {
        let secret = Secret::new();
        let mut value = signer
            .pics("sat", TAG, "look", std::slice::from_ref(&secret.pic), at_ms)
            .json;
        break_it(&secret, &mut value);
        out.push(Malformed {
            label,
            secret,
            json: value.to_string(),
            value: Some(value),
        });
    }
    // A frame cut off in the middle of its picture.
    let secret = Secret::new();
    let whole = signer
        .pics(
            "sat",
            TAG,
            &said(&secret),
            std::slice::from_ref(&secret.pic),
            at_ms,
        )
        .json
        .to_string();
    let at = whole
        .find(&secret.window)
        .expect("the window is in the frame")
        + 50;
    out.push(Malformed {
        label: "a frame cut off inside its picture",
        secret,
        json: whole[..at].to_string(),
        value: None,
    });
    out
}

fn find_leaks<'a>(
    channel: &str,
    cases: &[Malformed],
    frames: impl IntoIterator<Item = &'a String>,
    out: &mut Vec<Leak>,
) {
    for frame in frames {
        for case in cases {
            if case.secret.holds(frame) {
                out.push(Leak {
                    channel: channel.to_string(),
                    case: case.label,
                    shown: frame.chars().take(300).collect(),
                });
            }
        }
    }
}

struct MalformedObserved {
    leaks: Vec<Leak>,
    cases: usize,
    /// How many `bad ClientMsg` lines the capture gained (device path).
    bad_frame_warnings: usize,
    files_read: usize,
    /// What the daemon answered a good follow-up with (it kept serving).
    follow_up: Vec<Outcome>,
}

impl MalformedObserved {
    fn leaks_in(&self, prefix: &str) -> Vec<&Leak> {
        self.leaks
            .iter()
            .filter(|l| l.channel.starts_with(prefix))
            .collect()
    }
}

fn log_lines() -> Vec<String> {
    captured_logs().lines().map(str::to_owned).collect()
}

/// A paired device sends the malformed frames to a real primary with a real
/// satellite and a fake CLI behind a focus, every observer attached.
async fn malformed_device_scenario() -> MalformedObserved {
    let mut w = World::new(true).await;
    let fake = spawn_fake_session(&w.sat, TAG);
    open_registry(&w.sat, &[(TAG, "/code/blog")]);
    let mut primary_rx = w.primary.server.tx.subscribe();
    let mut sat_rx = w.sat.server.tx.subscribe();
    let mut other = Phone::new(&w.primary, "Watch iPad").await;
    attach_routed(&mut other.conn, "sat", TAG).await;
    attach_routed(&mut w.phone.conn, "sat", TAG).await;
    let mut tcp = w.primary.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;
    let mut plain_primary = w.primary.unix(vec![], false).await;
    let mut plain_sat = w.attach(TAG).await;
    w.app.watch_queue(TAG).await;
    w.app.inbox.clear();

    let cases = malformed_frames(&w.signer(), w.now_ms());
    let warned_before = captured_logs().matches("bad ClientMsg").count();
    for case in &cases {
        w.phone.conn.send_text(case.json.clone()).await;
    }
    // A good send after them: the connection and the daemon kept serving.
    let follow_up = w
        .signer()
        .send("sat", TAG, "after the bad ones", w.now_ms());
    let follow_up_id = action_id(&follow_up);
    w.phone.conn.send(&follow_up).await;
    let follow_up = w.phone.story(&follow_up_id).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    w.sat.server.broadcast(ServerMsg::Pong);
    w.primary.server.broadcast(ServerMsg::Pong);

    let mut leaks = Vec::new();
    let lines = log_lines();
    find_leaks("log", &cases, &lines, &mut leaks);
    let bad_frame_warnings = captured_logs()
        .matches("bad ClientMsg")
        .count()
        .saturating_sub(warned_before);

    find_leaks(
        "peer: the sending phone",
        &cases,
        &frames_of(&mut w.phone.conn).await,
        &mut leaks,
    );
    find_leaks(
        "peer: another device",
        &cases,
        &frames_of(&mut other.conn).await,
        &mut leaks,
    );
    find_leaks(
        "peer: a tcp peer",
        &cases,
        &frames_of(&mut tcp).await,
        &mut leaks,
    );
    find_leaks(
        "peer: a plain peer of the primary",
        &cases,
        &frames_of(&mut plain_primary).await,
        &mut leaks,
    );
    find_leaks(
        "peer: a plain peer of the satellite",
        &cases,
        &frames_of(&mut plain_sat).await,
        &mut leaks,
    );
    find_leaks(
        "peer: the primary's broadcast",
        &cases,
        &drain(&mut primary_rx),
        &mut leaks,
    );
    find_leaks(
        "peer: the satellite's broadcast",
        &cases,
        &drain(&mut sat_rx),
        &mut leaks,
    );
    find_leaks(
        "peer: the primary's rings",
        &cases,
        &ring_frames(&w.primary.server),
        &mut leaks,
    );
    find_leaks(
        "peer: the satellite's rings",
        &cases,
        &ring_frames(&w.sat.server),
        &mut leaks,
    );
    let cli: Vec<String> = stdin_frames(&fake).iter().map(|f| f.to_string()).collect();
    find_leaks("peer: the session's CLI", &cases, &cli, &mut leaks);
    w.app.send(&ClientMsg::Ping).await;
    w.app
        .next_matching("the Pong", |m| matches!(m, ServerMsg::Pong))
        .await;
    find_leaks(
        "peer: the operator app",
        &cases,
        &json_of(std::mem::take(&mut w.app.inbox)),
        &mut leaks,
    );

    let mut files = Vec::new();
    files_under(w.primary.tmp.path(), &mut files);
    files_under(w.sat.tmp.path(), &mut files);
    for path in &files {
        let text = std::fs::read(path)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        find_leaks(
            &format!("file: {}", path.display()),
            &cases,
            [&text],
            &mut leaks,
        );
    }
    MalformedObserved {
        leaks,
        cases: cases.len(),
        bad_frame_warnings,
        files_read: files.len(),
        follow_up,
    }
}

/// The same frames reach a real satellite from a hand-written primary, in the
/// three envelopes a primary may address a satellite with (`act`, `request`)
/// or a satellite itself sends (`client`).
async fn malformed_uplink_scenario() -> MalformedObserved {
    let fw = FakeWorld::with_session().await;
    let fake_cli = fw.cli.clone().unwrap();
    let mut local = Rig::unix_at(&fw.sat.socket, vec![]).await;
    local
        .send(&ClientMsg::SessionAttach {
            tag: TAG.into(),
            host: None,
            approval_cards: false,
        })
        .await;
    let mut sat_rx = fw.sat.server.tx.subscribe();
    let cases = malformed_frames(&fw.signer(), fw.now_ms());
    let envelope = |case: &Malformed, kind: &str| -> String {
        match &case.value {
            // Not JSON at all: sent as it is.
            None => case.json.clone(),
            Some(msg) => match kind {
                "act" => act_frame_json(&fw.device_id, msg),
                "client" => json!({"uplink": "client", "msg": msg}).to_string(),
                _ => json!({
                    "uplink": "request", "id": "r1", "msg": msg,
                    "device_id": fw.device_id,
                })
                .to_string(),
            },
        }
    };
    for case in &cases {
        for kind in ["act", "client", "request"] {
            fw.fake.send_raw(envelope(case, kind));
        }
    }
    // A good action after them: the satellite kept reading its uplink.
    let good = fw
        .signer()
        .send("sat", TAG, "after the bad ones", fw.now_ms());
    let follow_up = fw.run(&good).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    fw.sat.server.broadcast(ServerMsg::Pong);

    let mut leaks = Vec::new();
    find_leaks("log", &cases, &log_lines(), &mut leaks);
    find_leaks(
        "peer: a plain peer of the satellite",
        &cases,
        &frames_of(&mut local).await,
        &mut leaks,
    );
    find_leaks(
        "peer: the satellite's broadcast",
        &cases,
        &drain(&mut sat_rx),
        &mut leaks,
    );
    find_leaks(
        "peer: the satellite's rings",
        &cases,
        &ring_frames(&fw.sat.server),
        &mut leaks,
    );
    let upstream: Vec<String> = fw.fake.frames().iter().map(|f| f.to_string()).collect();
    find_leaks(
        "peer: the satellite's uplink",
        &cases,
        &upstream,
        &mut leaks,
    );
    let cli: Vec<String> = stdin_frames(&fake_cli)
        .iter()
        .map(|f| f.to_string())
        .collect();
    find_leaks("peer: the session's CLI", &cases, &cli, &mut leaks);
    let mut files = Vec::new();
    files_under(fw.sat.tmp.path(), &mut files);
    for path in &files {
        let text = std::fs::read(path)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        find_leaks(
            &format!("file: {}", path.display()),
            &cases,
            [&text],
            &mut leaks,
        );
    }
    MalformedObserved {
        leaks,
        cases: cases.len(),
        bad_frame_warnings: 0,
        files_read: files.len(),
        follow_up,
    }
}

fn assert_no_leaks(found: &[&Leak]) {
    assert!(found.is_empty(), "{found:#?}");
}

#[tokio::test]
async fn a_device_frame_that_does_not_decode_is_logged_without_its_content() {
    let o = malformed_device_scenario().await;
    assert!(
        o.bad_frame_warnings >= o.cases,
        "the primary noted each undecodable frame ({} of {}); the search is live",
        o.bad_frame_warnings,
        o.cases
    );
    assert_no_leaks(&o.leaks_in("log"));
}

#[tokio::test]
async fn a_device_frame_that_does_not_decode_reaches_no_peer() {
    let o = malformed_device_scenario().await;
    assert_no_leaks(&o.leaks_in("peer:"));
}

#[tokio::test]
async fn a_device_frame_that_does_not_decode_is_written_to_no_file() {
    let o = malformed_device_scenario().await;
    assert!(o.files_read > 0, "the daemons wrote files to look in");
    assert_no_leaks(&o.leaks_in("file:"));
}

#[tokio::test]
async fn a_device_that_sent_frames_that_do_not_decode_is_still_served() {
    let o = malformed_device_scenario().await;
    assert_eq!(
        o.follow_up.last().map(|x| x.0),
        Some(ActState::Delivered),
        "{:?}",
        o.follow_up
    );
}

#[tokio::test]
async fn an_uplink_frame_that_does_not_decode_is_logged_without_its_content() {
    let o = malformed_uplink_scenario().await;
    assert_no_leaks(&o.leaks_in("log"));
}

#[tokio::test]
async fn an_uplink_frame_that_does_not_decode_reaches_no_peer() {
    let o = malformed_uplink_scenario().await;
    assert_no_leaks(&o.leaks_in("peer:"));
}

#[tokio::test]
async fn an_uplink_frame_that_does_not_decode_is_written_to_no_file() {
    let o = malformed_uplink_scenario().await;
    assert!(o.files_read > 0, "the satellite wrote files to look in");
    assert_no_leaks(&o.leaks_in("file:"));
}

#[tokio::test]
async fn a_satellite_sent_uplink_frames_that_do_not_decode_still_serves_its_uplink() {
    let o = malformed_uplink_scenario().await;
    assert_eq!(
        o.follow_up.last().map(|x| x.0),
        Some(ActState::Delivered),
        "{:?}",
        o.follow_up
    );
}
