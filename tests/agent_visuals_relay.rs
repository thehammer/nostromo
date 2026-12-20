//! The relay of **agent visuals** (V-S1, the wire): the offer a phone is shown,
//! Show, and what the primary does with every answer (`docs/agent-visuals.md`,
//! "The wire" and "The relay").
//!
//! Three worlds:
//!
//! * a real primary and a real personal satellite "kobe" (its own picture
//!   store, a hermetic fake `claude`), two paired iPhones and the primary's Mac
//!   app: the offer reaches a phone right after the tool result, Show delivers
//!   the stored picture to the asking connection only, and each reason a Show
//!   can come to (`kept`, `pictures_off`, `expired`, `not_on_this_mac`,
//!   `host_unreachable`);
//! * a real primary with a hand-written satellite socket, which answers a Show as
//!   a misbehaving host would: every forged reply, a reply after 15 seconds, the
//!   allowance, a work host, a TCP peer, a satellite that sends a Show;
//! * a hand-written primary whose `Welcome` the test chooses: the flag
//!   `nostromo.show_picture` reads (C1) follows the feature and the uplink.
//!
//! The tool's success path runs for real here (the encoder child is found beside
//! the test executable, as in `tests/agent_visuals_tool.rs`), and so does the
//! session that carries its result to a phone: the fake `claude` replays the
//! call and its result as stream-json lines.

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

include!("support/agent_visuals_world.rs");

use nostromo::ipc::device_sharing::{MarkCode, MarkReason};
use nostromo::ipc::visual_wire::{VisualKind, VisualOffer};

fn decoded(raw: &[String]) -> Vec<ServerMsg> {
    raw.iter()
        .map(|r| serde_json::from_str(r).expect("a frame"))
        .collect()
}

/// The visual frames (answers to a Show) among `frames`.
fn visual_frames(frames: &[ServerMsg]) -> Vec<&ServerMsg> {
    frames.iter().filter(|m| is_visual_frame(m)).collect()
}

// ═════════════════════════════════════════════════════════════════════════════
// the offer
// ═════════════════════════════════════════════════════════════════════════════

/// The offer note directly after the tool's result, among `blocks`.
fn offer_after_result(blocks: &[TurnBlock], tool_use_id: &str) -> VisualOffer {
    let at = blocks
        .iter()
        .position(|b| {
            matches!(
                b,
                TurnBlock::ToolResult { tool_use_id: Some(id), .. } if id == tool_use_id
            )
        })
        .unwrap_or_else(|| panic!("the tool's result is in the transcript: {blocks:#?}"));
    match blocks.get(at + 1) {
        Some(TurnBlock::Note {
            note_kind: NoteKind::Visual,
            text,
            visual: Some(offer),
            ..
        }) => {
            assert_eq!(
                text,
                &format!(
                    "Picture shown to devices: {}",
                    offer.title.as_deref().unwrap()
                )
            );
            offer.clone()
        }
        other => panic!("the block after the result is not the offer: {other:?}"),
    }
}

fn assert_offer_matches_the_tool(offer: &VisualOffer, offered: &Offered) {
    let r = &offered.result;
    assert_eq!(offer.visual_id, offered.visual_id);
    assert_eq!(offer.visual_kind, VisualKind::Picture);
    assert_eq!(offer.title.as_deref(), r["title"].as_str());
    assert_eq!(Some(offer.description.as_str()), r["description"].as_str());
    assert_eq!(offer.media_type.as_str(), r["media_type"].as_str().unwrap());
    assert_eq!(Some(u64::from(offer.width)), r["width"].as_u64());
    assert_eq!(Some(u64::from(offer.height)), r["height"].as_u64());
    assert_eq!(Some(offer.bytes), r["bytes"].as_u64());
    assert_eq!(
        offer.expires_at.to_rfc3339_opts(SecondsFormat::Secs, true),
        r["expires_at"].as_str().unwrap()
    );
}

#[tokio::test]
async fn the_offer_reaches_a_phone_right_after_the_tool_result_live_and_in_a_snapshot() {
    let mut w = World::new().await;
    // The primary's Welcome (read by the real uplink) raised the flag the tool reads.
    assert!(w.sat.flag.load(Ordering::SeqCst));
    let offered = w.offer().await;

    // Live: the phone attached before the offer.
    w.phone.conn.sync().await;
    let live = blocks_in(&decoded(&w.phone.conn.raw));
    let offer = offer_after_result(&live, "toolu_pic1");
    assert_offer_matches_the_tool(&offer, &offered);
    let notes = live.iter().filter(|b| visual_note(b)).count();
    assert_eq!(notes, 1, "one offer, once: {live:#?}");

    // The call before it: the title, and no path.
    let call = live
        .iter()
        .find_map(|b| match b {
            TurnBlock::ToolCall {
                tool_name,
                input_summary,
                input_full,
                target,
                ..
            } if tool_name == TOOL => {
                Some((input_summary.clone(), input_full.clone(), target.clone()))
            }
            _ => None,
        })
        .expect("the tool call reached the phone");
    assert_eq!(call.0, "Icon candidates, sheet 2 of 3");
    assert_eq!(call.2, None);
    let input: Value = serde_json::from_str(&call.1).unwrap();
    assert!(input.get("path").is_none(), "{input}");
    assert_eq!(input["title"], offered.result["title"]);

    // In a snapshot: a phone that attaches afterwards, and the Mac app, in the same place.
    let mut late = Dev::phone(&w.primary, "Late iPhone").await;
    attach_routed(&mut late.conn, HOST, TAG).await;
    late.conn.sync().await;
    let snap = decoded(&late.conn.raw);
    let turns = snap
        .iter()
        .find_map(snapshot_turns)
        .expect("a snapshot of the finished turn");
    let blocks: Vec<TurnBlock> = turns.iter().flat_map(|t| t.blocks.clone()).collect();
    assert_offer_matches_the_tool(&offer_after_result(&blocks, "toolu_pic1"), &offered);

    w.mac.sync().await;
    let mac = blocks_in(&decoded(&w.mac.raw));
    assert_offer_matches_the_tool(&offer_after_result(&mac, "toolu_pic1"), &offered);
}

#[tokio::test]
async fn an_offer_is_made_of_the_tools_result_only_a_refusal_offers_nothing() {
    let mut w = World::new().await;
    let refused =
        json!({"ok": false, "error": "path_not_allowed", "detail": "that file may not be shown"});
    let lines = vec![
        text_line("Trying."),
        tool_line(
            "toolu_no",
            TOOL,
            json!({"path": "/etc/hosts", "description": "d"}),
        ),
        result_line("toolu_no", &refused.to_string(), false),
    ];
    w.replay("refusal", &lines).await;
    w.phone.conn.sync().await;
    let blocks = blocks_in(&decoded(&w.phone.conn.raw));
    assert!(
        blocks
            .iter()
            .any(|b| matches!(b, TurnBlock::ToolResult { .. })),
        "the result is shown"
    );
    assert!(blocks.iter().all(|b| !visual_note(b)), "{blocks:#?}");
}

// ═════════════════════════════════════════════════════════════════════════════
// Show
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn show_delivers_the_stored_picture_to_the_asking_connection_only() {
    let mut w = World::new().await;
    let offered = w.offer().await;
    w.phone2.conn.sync().await;
    w.phone2.conn.take_all();
    w.mac.sync().await;
    w.mac.take_all();

    // A new iPhone is on the View tier (`Dev::phone` checks) and may Show.
    let id = tap(&mut w.phone.conn, Some(HOST), TAG, &offered.visual_id).await;
    match answer_to(&mut w.phone.conn, &id).await {
        ServerMsg::VisualData {
            host,
            tag,
            visual_id,
            show_id,
            media_type,
            width,
            height,
            data,
        } => {
            assert_eq!(host.as_deref(), Some(HOST));
            assert_eq!(tag, TAG);
            assert_eq!(visual_id, offered.visual_id);
            assert_eq!(show_id, id);
            assert_eq!(media_type.as_str(), "image/png");
            assert_eq!((width, height), (48, 48));
            assert_eq!(
                STANDARD.decode(data).unwrap(),
                offered.stored,
                "the picture arrives as the Mac stored it"
            );
        }
        other => panic!("expected the picture, got {other:?}"),
    }

    // Nobody else is sent anything about it.
    for (what, conn) in [
        ("the second phone", &mut w.phone2.conn),
        ("the Mac app", &mut w.mac),
    ] {
        let frames = quiet_then_sync(conn, Duration::from_millis(600)).await;
        assert!(visual_frames(&frames).is_empty(), "{what}: {frames:?}");
    }
    // The first phone is sent exactly one answer.
    let more = quiet_then_sync(&mut w.phone.conn, Duration::from_millis(300)).await;
    assert!(visual_frames(&more).is_empty(), "{more:?}");

    // The picture stays for 24 hours: a new tap (a new show_id) is answered again.
    let again = tap(&mut w.phone.conn, Some(HOST), TAG, &offered.visual_id).await;
    assert!(matches!(
        answer_to(&mut w.phone.conn, &again).await,
        ServerMsg::VisualData { .. }
    ));
}

#[tokio::test]
async fn a_show_id_is_single_use_from_any_connection() {
    let mut w = World::new().await;
    let offered = w.offer_stored("offer").await;
    let id = tap(&mut w.phone.conn, Some(HOST), TAG, &offered.visual_id).await;
    assert!(matches!(
        answer_to(&mut w.phone.conn, &id).await,
        ServerMsg::VisualData { .. }
    ));
    // The same id again: on the same connection, and on the other phone's.
    w.phone
        .conn
        .send(&visual_show(Some(HOST), TAG, &offered.visual_id, &id))
        .await;
    assert_eq!(
        reason_of(&answer_to(&mut w.phone.conn, &id).await),
        VisualUnavailableReason::NotAllowed
    );
    w.phone2
        .conn
        .send(&visual_show(Some(HOST), TAG, &offered.visual_id, &id))
        .await;
    assert_eq!(
        reason_of(&answer_to(&mut w.phone2.conn, &id).await),
        VisualUnavailableReason::NotAllowed
    );
    // No second picture went anywhere.
    for conn in [&mut w.phone.conn, &mut w.phone2.conn] {
        let frames = quiet_then_sync(conn, Duration::from_millis(400)).await;
        assert!(
            !frames
                .iter()
                .any(|m| matches!(m, ServerMsg::VisualData { .. })),
            "{frames:?}"
        );
    }
}

// ── why not ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_focus_kept_after_the_offer_is_answered_kept() {
    let mut w = World::new().await;
    let offered = w.offer_stored("offer").await;
    w.sat
        .session_mgr
        .lock()
        .unwrap()
        .sensitive_tags()
        .mark_tag(TAG);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        show_reason(&mut w.phone.conn, Some(HOST), TAG, &offered.visual_id).await,
        VisualUnavailableReason::Kept
    );
    // The bytes did not go anywhere.
    let frames = quiet_then_sync(&mut w.phone.conn, Duration::from_millis(300)).await;
    assert!(!frames
        .iter()
        .any(|m| matches!(m, ServerMsg::VisualData { .. })));
}

#[tokio::test]
async fn a_satellite_with_pictures_off_answers_pictures_off() {
    let mut w = World::with(Opts {
        share_pictures: false,
        ..Opts::default()
    })
    .await;
    // Not through the tool: it refuses on a Mac that shares no pictures.
    let refused = show_picture(&w.tool, &w.args(), Some(TAG)).await;
    assert_eq!(refused["error"], json!("pictures_off"), "{refused}");
    // But a picture the store holds (offered while the switch was on) is not handed out.
    let offered = w.offer_stored("offer").await;
    assert_eq!(
        show_reason(&mut w.phone.conn, Some(HOST), TAG, &offered.visual_id).await,
        VisualUnavailableReason::PicturesOff
    );
}

#[tokio::test]
async fn a_picture_past_its_24_hours_or_one_the_mac_never_held_is_expired() {
    let mut w = World::new().await;
    let offered = w.offer_stored("offer").await;
    // Not yet expired: shown.
    assert!(matches!(
        {
            let id = tap(&mut w.phone.conn, Some(HOST), TAG, &offered.visual_id).await;
            answer_to(&mut w.phone.conn, &id).await
        },
        ServerMsg::VisualData { .. }
    ));
    // One that was never offered.
    assert_eq!(
        show_reason(
            &mut w.phone.conn,
            Some(HOST),
            TAG,
            "v_AAAAAAAAAAAAAAAAAAAAAA"
        )
        .await,
        VisualUnavailableReason::Expired
    );
    // The store's clock moves past the 24 hours.
    w.sat.skew.store(24 * 3600 + 5, Ordering::SeqCst);
    assert_eq!(
        show_reason(&mut w.phone.conn, Some(HOST), TAG, &offered.visual_id).await,
        VisualUnavailableReason::Expired
    );
    let frames = quiet_then_sync(&mut w.phone.conn, Duration::from_millis(300)).await;
    assert!(!frames
        .iter()
        .any(|m| matches!(m, ServerMsg::VisualData { .. })));
}

#[tokio::test]
async fn a_show_with_no_host_is_not_on_this_mac_and_a_kept_primary_focus_is_kept() {
    let primary = Rig::new().await;
    let mut phone = Dev::phone(&primary, "Rivera iPhone").await;
    assert_eq!(
        show_reason(&mut phone.conn, None, "own-1", VID).await,
        VisualUnavailableReason::NotOnThisMac
    );
    // The answer to a Show names no host when the Show named none.
    let id = tap(&mut phone.conn, None, "own-1", VID).await;
    match answer_to(&mut phone.conn, &id).await {
        ServerMsg::VisualUnavailable {
            host,
            tag,
            visual_id,
            ..
        } => {
            assert_eq!(host, None);
            assert_eq!(tag, "own-1");
            assert_eq!(visual_id, VID);
        }
        other => panic!("{other:?}"),
    }
    // A focus the owner's sharing rules keep from devices is never confirmed.
    let tags = primary.session_mgr.lock().unwrap().sensitive_tags();
    tags.mark_tag_for("own-1", MarkReason::new(MarkCode::WorkItem, Utc::now()));
    tags.apply_setting(false, false);
    assert_eq!(
        show_reason(&mut phone.conn, None, "own-1", VID).await,
        VisualUnavailableReason::Kept
    );
}

#[tokio::test]
async fn a_host_that_is_gone_or_never_came_is_unreachable() {
    let w = RawWorld::new().await;
    let RawWorld {
        mut phone,
        sat,
        primary,
        ..
    } = w;
    // Never connected.
    assert_eq!(
        show_reason(&mut phone.conn, Some(WORK_HOST), TAG, VID).await,
        VisualUnavailableReason::HostUnreachable
    );
    // Connected, then gone.
    assert!(primary.hub.router().is_connected(HOST));
    drop(sat);
    Rig::wait_until("the primary to see the host leave", || {
        !primary.hub.router().is_connected(HOST)
    })
    .await;
    assert_eq!(
        show_reason(&mut phone.conn, Some(HOST), TAG, VID).await,
        VisualUnavailableReason::HostUnreachable
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// a host that answers wrongly
// ═════════════════════════════════════════════════════════════════════════════

fn small_png() -> (Vec<u8>, u32, u32) {
    (make::png(&make::smooth(8, 8)), 8, 8)
}

#[tokio::test]
async fn an_honest_reply_is_relayed_unchanged_to_the_asker() {
    let mut w = RawWorld::new().await;
    let (png, wd, ht) = small_png();
    let (show_id, req) = w.tapped(VID).await;
    let sent = data_frame(&show_id, VID, &png, wd, ht);
    w.sat.reply(&req, sent.clone()).await;
    let got = answer_to(&mut w.phone.conn, &show_id).await;
    assert_eq!(
        serde_json::to_value(&got).unwrap(),
        serde_json::to_value(&sent).unwrap(),
        "nothing is re-encoded or re-written"
    );
}

#[tokio::test]
async fn a_forged_reply_is_dropped_and_the_asker_is_told_not_allowed() {
    let mut w = RawWorld::new().await;
    let (png, wd, ht) = small_png();
    let jpeg = make::jpeg(&make::smooth(8, 8));
    let mut over_cap = png.clone();
    over_cap.resize(MIB + 1, 0);
    // Padded standard base64 of exactly the longest length a 1 MiB picture has: it
    // passes the length bound and fails the decoded one.
    assert_eq!(STANDARD.encode(&over_cap).len(), 4 * MIB.div_ceil(3));

    type Forge = Box<dyn Fn(&str) -> ServerMsg>;
    let good = {
        let png = png.clone();
        move |show_id: &str| data_frame(show_id, VID, &png, wd, ht)
    };
    let mut cases: Vec<(&str, Forge)> = Vec::new();
    {
        let g = good.clone();
        cases.push((
            "a wrong show_id",
            Box::new(move |_: &str| g(&new_show_id())),
        ));
    }
    {
        let png = png.clone();
        cases.push((
            "a wrong visual_id",
            Box::new(move |s: &str| data_frame(s, "v_BBBBBBBBBBBBBBBBBBBBBB", &png, wd, ht)),
        ));
    }
    {
        let g = good.clone();
        cases.push((
            "a wrong tag",
            Box::new(move |s: &str| match g(s) {
                ServerMsg::VisualData {
                    host,
                    visual_id,
                    show_id,
                    media_type,
                    width,
                    height,
                    data,
                    ..
                } => ServerMsg::VisualData {
                    host,
                    tag: "another-focus".into(),
                    visual_id,
                    show_id,
                    media_type,
                    width,
                    height,
                    data,
                },
                _ => unreachable!(),
            }),
        ));
    }
    for host in [Some(WORK_HOST.to_string()), None] {
        let g = good.clone();
        cases.push((
            "a wrong host field",
            Box::new(move |s: &str| match g(s) {
                ServerMsg::VisualData {
                    tag,
                    visual_id,
                    show_id,
                    media_type,
                    width,
                    height,
                    data,
                    ..
                } => ServerMsg::VisualData {
                    host: host.clone(),
                    tag,
                    visual_id,
                    show_id,
                    media_type,
                    width,
                    height,
                    data,
                },
                _ => unreachable!(),
            }),
        ));
    }
    cases.push((
        "base64 over the length bound",
        Box::new(move |s: &str| ServerMsg::VisualData {
            host: Some(HOST.into()),
            tag: TAG.into(),
            visual_id: VID.into(),
            show_id: s.into(),
            media_type: nostromo::ipc::act::images::ImageMediaType::Png,
            width: 8,
            height: 8,
            data: "A".repeat(4 * MIB.div_ceil(3) + 4),
        }),
    ));
    cases.push((
        "a decoded length over the cap",
        Box::new(move |s: &str| data_frame(s, VID, &over_cap, 8, 8)),
    ));
    cases.push((
        "no bytes at all",
        Box::new(move |s: &str| data_frame(s, VID, &[], 8, 8)),
    ));
    {
        let jpeg = jpeg.clone();
        cases.push((
            "a JPEG labelled PNG",
            Box::new(move |s: &str| data_frame(s, VID, &jpeg, 8, 8)),
        ));
    }
    {
        let png = png.clone();
        cases.push((
            "dimensions that differ from the header",
            Box::new(move |s: &str| data_frame(s, VID, &png, wd + 1, ht)),
        ));
    }
    {
        let png = png.clone();
        cases.push((
            "dimensions past 2048",
            Box::new(move |s: &str| data_frame(s, VID, &png, 2049, 2049)),
        ));
    }
    cases.push((
        "bytes that are no picture",
        Box::new(move |s: &str| data_frame(s, VID, b"not a picture at all", 8, 8)),
    ));

    for (what, forge) in &cases {
        let (show_id, req) = w.tapped(VID).await;
        w.sat.reply(&req, forge(&show_id)).await;
        match answer_to(&mut w.phone.conn, &show_id).await {
            ServerMsg::VisualUnavailable {
                reason,
                show_id: told,
                ..
            } => {
                assert_eq!(reason, VisualUnavailableReason::NotAllowed, "{what}");
                assert_eq!(told, show_id, "{what}: the answer is to this tap");
            }
            other => panic!("{what}: the asker was sent {other:?}"),
        }
        // Used up: the same request id answered again finds nothing.
        w.sat.reply(&req, good(&show_id)).await;
    }
    // Neither phone was ever sent a picture, nor a second answer.
    for conn in [&mut w.phone.conn, &mut w.phone2.conn] {
        let frames = quiet_then_sync(conn, Duration::from_millis(500)).await;
        assert!(
            !frames
                .iter()
                .any(|m| matches!(m, ServerMsg::VisualData { .. })),
            "{frames:?}"
        );
        assert!(visual_frames(&frames).is_empty(), "{frames:?}");
    }
    let all = decoded(&w.phone.conn.raw);
    assert!(!all
        .iter()
        .any(|m| matches!(m, ServerMsg::VisualData { .. })));
}

#[tokio::test]
async fn a_reply_to_a_request_nobody_made_is_dropped_and_nothing_is_sent() {
    let mut w = RawWorld::new().await;
    let (png, wd, ht) = small_png();
    let (show_id, req) = w.tapped(VID).await;
    // A guessed id, and an id with the right shape that is not outstanding.
    for id in [
        "not-an-id",
        "req-9999999",
        "ffffffffffffffffffffffffffffffff",
    ] {
        w.sat
            .reply(id, data_frame(&show_id, VID, &png, wd, ht))
            .await;
    }
    let frames = quiet_then_sync(&mut w.phone.conn, Duration::from_millis(500)).await;
    assert!(visual_frames(&frames).is_empty(), "{frames:?}");
    // The real request is still outstanding and answered normally.
    w.sat
        .reply(&req, data_frame(&show_id, VID, &png, wd, ht))
        .await;
    assert!(matches!(
        answer_to(&mut w.phone.conn, &show_id).await,
        ServerMsg::VisualData { .. }
    ));
}

/// The primary measures a Show's 15 seconds on the real clock (`Instant::now()`),
/// not on tokio's, so a paused tokio clock cannot move it: this test waits.
#[tokio::test]
async fn a_reply_after_fifteen_seconds_is_dropped_and_the_phone_is_told_nothing() {
    let mut w = RawWorld::new().await;
    let (png, wd, ht) = small_png();
    let (show_id, req) = w.tapped(VID).await;
    tokio::time::sleep(Duration::from_millis(15_600)).await;
    w.sat
        .reply(&req, data_frame(&show_id, VID, &png, wd, ht))
        .await;
    let frames = quiet_then_sync(&mut w.phone.conn, Duration::from_millis(800)).await;
    assert!(
        visual_frames(&frames).is_empty(),
        "a late reply reached the phone: {frames:?}"
    );
    // A prompt reply to a new tap is delivered (the drop was the lateness).
    let (second, req2) = w.tapped(VID).await;
    w.sat
        .reply(&req2, data_frame(&second, VID, &png, wd, ht))
        .await;
    assert!(matches!(
        answer_to(&mut w.phone.conn, &second).await,
        ServerMsg::VisualData { .. }
    ));
}

// ── the allowance ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_device_that_spent_its_minute_is_rate_limited_and_the_host_is_not_asked() {
    let mut w = RawWorld::new().await;
    let pic = noise_pic(560, 560);
    assert!(
        pic.bytes.len() > 900_000 && pic.bytes.len() < MIB,
        "a picture near the cap: {}",
        pic.bytes.len()
    );
    // 6 MiB a minute, counted on delivered bytes, and a Show is checked against
    // the worst case (1 MiB): six deliveries of about 0.9 MB leave no room.
    for n in 0..6 {
        let (show_id, req) = w.tapped(VID).await;
        w.sat
            .reply(
                &req,
                data_frame(&show_id, VID, &pic.bytes, pic.width, pic.height),
            )
            .await;
        assert!(
            matches!(
                answer_to(&mut w.phone.conn, &show_id).await,
                ServerMsg::VisualData { .. }
            ),
            "delivery {n}"
        );
    }
    assert_eq!(w.sat.shows_seen(), 6);
    let id = tap(&mut w.phone.conn, Some(HOST), TAG, VID).await;
    assert_eq!(
        reason_of(&answer_to(&mut w.phone.conn, &id).await),
        VisualUnavailableReason::RateLimited
    );
    w.sat.settle().await;
    assert_eq!(
        w.sat.shows_seen(),
        6,
        "the host was sent no seventh request"
    );

    // The allowance is the device's own: the other phone is not limited.
    let id2 = tap(&mut w.phone2.conn, Some(HOST), TAG, VID).await;
    let (_req_id, msg) = w.sat.next_show().await;
    assert_eq!(msg["show_id"], json!(id2));
}

// ── a work host ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_show_naming_a_work_host_is_not_allowed_and_the_host_is_not_asked() {
    let mut w = RawWorld::with_egress(Egress::Work).await;
    assert_eq!(
        show_reason(&mut w.phone.conn, Some(HOST), TAG, VID).await,
        VisualUnavailableReason::NotAllowed
    );
    w.sat.settle().await;
    assert_eq!(w.sat.shows_seen(), 0);
}

#[tokio::test]
async fn a_work_host_cannot_publish_an_offer_or_a_picture_to_anyone() {
    let mut w = RawWorld::with_egress(Egress::Work).await;
    let mut rx = w.primary.server.tx.subscribe();
    let (png, wd, ht) = small_png();
    let offer = TurnBlock::Note {
        note_kind: NoteKind::Visual,
        text: "Picture shown to devices: Sheet".into(),
        ts: Utc::now(),
        visual: Some(VisualOffer {
            visual_id: VID.into(),
            visual_kind: VisualKind::Picture,
            title: Some("Sheet".into()),
            description: "d".into(),
            media_type: nostromo::ipc::act::images::ImageMediaType::Png,
            width: wd,
            height: ht,
            bytes: png.len() as u64,
            expires_at: Utc::now() + chrono::Duration::hours(24),
        }),
    };
    for msg in [
        ServerMsg::SessionTurnDelta {
            tag: TAG.into(),
            delta: TurnDelta::BlockAppended {
                turn_id: "t0".into(),
                block: offer.clone(),
            },
            host: Some(HOST.into()),
        },
        ServerMsg::SessionTurnDelta {
            tag: TAG.into(),
            delta: TurnDelta::Note {
                turn_id: None,
                block: offer,
            },
            host: Some(HOST.into()),
        },
        data_frame(&new_show_id(), VID, &png, wd, ht),
        ServerMsg::VisualUnavailable {
            host: Some(HOST.into()),
            tag: TAG.into(),
            visual_id: VID.into(),
            show_id: new_show_id(),
            reason: VisualUnavailableReason::Expired,
        },
    ] {
        w.sat.send(&UplinkFrame::Publish { msg }).await;
    }
    w.sat.settle().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let broadcast = drain(&mut rx);
    let phone = frames_of(&mut w.phone.conn).await;
    let phone2 = frames_of(&mut w.phone2.conn).await;
    for (what, frames) in [
        ("the primary's broadcast channel", &broadcast),
        (
            "the primary's replay rings",
            &ring_frames(&w.primary.server),
        ),
        ("the first phone", &phone),
        ("the second phone", &phone2),
    ] {
        let hits: Vec<&String> = frames
            .iter()
            .filter(|f| {
                f.contains(VID)
                    || f.contains("\"note_kind\":\"visual\"")
                    || f.contains("\"visual_data\"")
                    || f.contains("\"visual_unavailable\"")
            })
            .collect();
        assert!(hits.is_empty(), "{what}: {hits:#?}");
    }
}

// ── who may ask ───────────────────────────────────────────────────────────────

/// Anyone but a paired iPhone or iPad is refused: nothing is routed, no picture
/// is sent, and whatever they are told confirms nothing about any picture or
/// host. A TCP peer is refused by `network_policy` (`requires_secure_connection`);
/// the Mac app is told it is not a paired device (an error, never a visual frame:
/// those are written to a paired device alone).
#[tokio::test]
async fn a_tcp_peer_and_the_mac_app_cannot_ask_for_a_picture_and_the_host_is_not_asked() {
    let mut w = RawWorld::new().await;
    let mut tcp = w.primary.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;
    let mut mac = w.primary.unix(vec![], true).await;
    for (what, conn) in [("a TCP peer", &mut tcp), ("the Mac app", &mut mac)] {
        conn.take_all();
        conn.send(&visual_show(Some(HOST), TAG, VID, &new_show_id()))
            .await;
        let frames = quiet_then_sync(conn, Duration::from_millis(500)).await;
        assert!(
            !frames
                .iter()
                .any(|m| matches!(m, ServerMsg::VisualData { .. })),
            "{what} was sent a picture: {frames:?}"
        );
        assert!(
            frames.iter().any(|m| matches!(m, ServerMsg::Error { .. })),
            "{what} was refused with an error: {frames:?}"
        );
        if what == "a TCP peer" {
            assert!(
                frames.iter().any(|m| matches!(
                    m,
                    ServerMsg::Error { message } if message.starts_with("requires_secure_connection")
                )),
                "{what}: {frames:?}"
            );
        }
        for m in &frames {
            let refusal = matches!(
                m,
                ServerMsg::Error { message } if message.starts_with("requires_secure_connection")
            ) || matches!(
                m,
                ServerMsg::VisualUnavailable {
                    reason: VisualUnavailableReason::NotAllowed,
                    ..
                }
            );
            assert!(
                refusal || !is_visual_frame(m),
                "{what} was told more than a refusal: {m:?}"
            );
        }
    }
    w.sat.settle().await;
    assert_eq!(
        w.sat.shows_seen(),
        0,
        "nothing was routed for either of them"
    );
}

#[tokio::test]
async fn a_satellite_that_sends_a_show_up_its_uplink_is_refused_and_nothing_is_routed() {
    let mut w = RawWorld::new().await;
    let mut other = RawSat::connect(&w.primary, WORK_HOST, Egress::Personal).await;
    other.publish_focuses(&w.primary, &[TAG]).await;
    // kobe asks the primary for a picture of sendai: a satellite publishes, it does not consume.
    w.sat
        .send(&UplinkFrame::Client {
            msg: visual_show(Some(WORK_HOST), TAG, VID, &new_show_id()),
        })
        .await;
    w.sat.settle().await;
    other.settle().await;
    assert_eq!(other.shows_seen(), 0, "the Show was routed");
    assert!(
        !w.sat
            .seen
            .iter()
            .any(|f| f.to_string().contains("\"visual_data\"")),
        "a picture was sent to a satellite"
    );
    assert!(
        w.sat
            .seen
            .iter()
            .any(|f| f.to_string().contains("requires_secure_connection")),
        "the satellite was refused: {:#?}",
        w.sat.seen
    );
    let frames = quiet_then_sync(&mut w.phone.conn, Duration::from_millis(300)).await;
    assert!(visual_frames(&frames).is_empty(), "{frames:?}");
}

// ═════════════════════════════════════════════════════════════════════════════
// C1: the flag follows the primary's Welcome and the uplink
// ═════════════════════════════════════════════════════════════════════════════

/// A satellite dialing a hand-written primary, the real tool beside it, and a
/// picture it may show.
struct C1 {
    fake: FakePrimary,
    sat: Sat,
    tool: McpSharedState,
    args: Value,
    _tree: Tree,
}

fn quick() -> UplinkTimings {
    UplinkTimings {
        connect: Duration::from_millis(1500),
        welcome: Duration::from_millis(1500),
        ..UplinkTimings::default()
    }
}

async fn c1(features: &[&str]) -> C1 {
    let fake = fake_primary(features).await;
    let pic = noise_pic(48, 48);
    let tree = picture_tree(&canary(), &pic);
    let sat = start_sat(
        fake.url(),
        "tok",
        HOST,
        Egress::Personal,
        &SatOpts {
            timings: Some(quick()),
            ..SatOpts::default()
        },
    );
    open_registry(&sat, &[(TAG, &tree.dir.path().to_string_lossy())]);
    let tool = tool_state(&sat);
    let args = json!({
        "path": tree.file.to_string_lossy(),
        "title": "Sheet",
        "description": "A sheet of noise",
    });
    C1 {
        fake,
        sat,
        tool,
        args,
        _tree: tree,
    }
}

impl C1 {
    async fn call(&self) -> Value {
        show_picture(&self.tool, &self.args, Some(TAG)).await
    }

    /// The uplink session is established (the primary read the satellite's
    /// subscribe, which follows its look at the `Welcome`).
    async fn established(&self) {
        wait_for(
            "the session to be established",
            Duration::from_secs(10),
            || self.fake.subscribes() >= 1,
        )
        .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

#[tokio::test]
async fn a_welcome_that_lists_the_feature_raises_the_flag_and_the_tool_succeeds() {
    let c = c1(&["uplink", "agent_visuals_v1"]).await;
    wait_for("the flag to be raised", Duration::from_secs(10), || {
        c.sat.flag.load(Ordering::SeqCst)
    })
    .await;
    let resp = c.call().await;
    assert_eq!(resp["ok"], json!(true), "{resp}");
}

#[tokio::test]
async fn a_welcome_without_the_feature_leaves_the_flag_down_and_the_tool_refuses() {
    let c = c1(&["uplink"]).await;
    c.established().await;
    assert!(!c.sat.flag.load(Ordering::SeqCst));
    let resp = c.call().await;
    assert_eq!(resp["ok"], json!(false), "{resp}");
    assert_eq!(resp["error"], json!("primary_not_ready"), "{resp}");
    // Nothing was stored by the refused call.
    let mut files = Vec::new();
    files_under(c.sat.store.dir(), &mut files);
    assert!(
        files
            .iter()
            .all(|f| f.file_name().is_some_and(|n| n == "index.jsonl")),
        "{files:?}"
    );
}

#[tokio::test]
async fn the_flag_goes_down_with_the_uplink_and_comes_back_with_a_welcome_that_lists_the_feature() {
    let c = c1(&["uplink", "agent_visuals_v1"]).await;
    wait_for("the flag to be raised", Duration::from_secs(10), || {
        c.sat.flag.load(Ordering::SeqCst)
    })
    .await;
    assert_eq!(c.call().await["ok"], json!(true));

    // The primary goes away and cannot be dialled.
    c.fake.set_reception(Reception::Refuse);
    c.fake.kick();
    wait_for("the flag to go down", Duration::from_secs(10), || {
        !c.sat.flag.load(Ordering::SeqCst)
    })
    .await;
    let resp = c.call().await;
    assert_eq!(resp["error"], json!("primary_not_ready"), "{resp}");

    // It comes back, but an older one: no feature, no flag.
    c.fake.set_features(&["uplink"]);
    c.fake.set_reception(Reception::Welcome);
    let before = c.fake.subscribes();
    wait_for("a new session", Duration::from_secs(20), || {
        c.fake.subscribes() > before
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !c.sat.flag.load(Ordering::SeqCst),
        "an older primary does not raise it"
    );
    assert_eq!(c.call().await["error"], json!("primary_not_ready"));

    // And a Tokyo that was updated: the flag is up again.
    c.fake.set_features(&["uplink", "agent_visuals_v1"]);
    c.fake.kick();
    wait_for("the flag to come back", Duration::from_secs(20), || {
        c.sat.flag.load(Ordering::SeqCst)
    })
    .await;
    assert_eq!(c.call().await["ok"], json!(true));
}
