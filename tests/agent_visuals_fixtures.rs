//! Golden wire frames for agent visuals (V-S1), the contract the Kit and iOS
//! jobs build against: `tests/fixtures/agent_visuals/*.json`.
//!
//! The files a Rust type can produce are written from the real types. Four
//! hold what Rust cannot serialise (a newer daemon's unknown kind, a
//! malformed `visual`, an unknown note kind, an unknown reason); they are built
//! from `serde_json::Value`s, and the test also asserts how Rust decodes them.
//! After an intended change regenerate with `UPDATE_GOLDEN=1` in the RWX
//! sandbox and review the diff (the Swift side must still decode every file).
//! Everything is fixed, so the output is reproducible.

use std::path::PathBuf;

use base64::Engine;
use chrono::{TimeZone, Utc};
use nostromo::ipc::act::images::{dimensions, ImageMediaType};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg, FEATURE_AGENT_VISUALS, PROTOCOL_VERSION};
use nostromo::ipc::stream_json::{Turn, TurnBlock, TurnDelta};
use nostromo::ipc::visual_wire::{VisualKind, VisualOffer, VisualUnavailableReason};
use nostromo::model::notes::NoteKind;
use serde::Serialize;
use serde_json::{json, Value};

const HOST: &str = "kobe";
const TAG: &str = "coordinator";
const VISUAL_ID: &str = "v_3q2LxV0dQ6m8f1Zt4bKc9A";
const SHOW_ID: &str = "s_9xT4nQ2mV7bH1kLw0pRzEg";
const TITLE: &str = "Icon candidates, sheet 2 of 3";
const DESCRIPTION: &str =
    "Twelve app icon variants on dark and light backgrounds, numbered 1 to 12";

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/agent_visuals")
        .join(name)
}

fn rendered<T: Serialize>(msg: &T) -> String {
    let mut text = serde_json::to_string_pretty(msg).expect("serialise");
    text.push('\n');
    text
}

/// Compares `msg`'s rendering with the committed file, or writes the file when
/// `UPDATE_GOLDEN=1`. Returns the file's text.
fn check_golden<T: Serialize>(name: &str, msg: &T) -> String {
    let want = rendered(msg);
    let path = fixture_path(name);
    if std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &want).unwrap_or_else(|e| panic!("write {path:?}: {e}"));
        return want;
    }
    let have = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("{path:?} is missing ({e}); generate it with UPDATE_GOLDEN=1 on this test file")
    });
    assert!(
        have == want,
        "{name} drifted from what serde produces; if the change is intended, regenerate it \
         with UPDATE_GOLDEN=1 and review the diff\n--- file\n{have}\n--- serde\n{want}"
    );
    have
}

fn at(h: u32, m: u32, s: u32, ms: u32) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 19, h, m, s).unwrap() + chrono::Duration::milliseconds(ms.into())
}

fn encoded(format: image::ImageFormat) -> Vec<u8> {
    let img = image::RgbImage::from_fn(2, 2, |x, y| {
        image::Rgb([60 * x as u8 + 80, 40 * y as u8 + 90, 150])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut out, format)
        .unwrap();
    out.into_inner()
}

fn offer() -> VisualOffer {
    VisualOffer {
        visual_id: VISUAL_ID.into(),
        visual_kind: VisualKind::Picture,
        title: Some(TITLE.into()),
        description: DESCRIPTION.into(),
        media_type: ImageMediaType::Jpeg,
        width: 1600,
        height: 1000,
        bytes: 419_840,
        expires_at: Utc.with_ymd_and_hms(2026, 12, 20, 20, 41, 7).unwrap(),
    }
}

fn note() -> TurnBlock {
    let offer = offer();
    TurnBlock::Note {
        note_kind: NoteKind::Visual,
        text: offer.note_text(),
        ts: at(20, 41, 7, 120),
        visual: Some(offer),
    }
}

fn turn_of(blocks: Vec<TurnBlock>) -> Turn {
    Turn {
        id: "turn-7".into(),
        user_input: "Show me the second icon sheet".into(),
        timestamp: Some("2026-12-19T20:41:00Z".into()),
        blocks,
        is_complete: true,
        origin: None,
        user_parts: Vec::new(),
        sent_from: None,
        image_count: 0,
    }
}

fn the_turn() -> Turn {
    let input_full = serde_json::to_string_pretty(&json!({
        "description": DESCRIPTION,
        "title": TITLE,
        "view_id": TAG,
    }))
    .unwrap();
    let result = json!({
        "ok": true, "visual_id": VISUAL_ID, "width": 1600, "height": 1000, "bytes": 419_840,
        "media_type": "image/jpeg", "expires_at": "2026-12-20T20:41:07Z",
        "message": "Offered to the operator's devices: 1600 × 1000, 410 KB, until 2:41 pm tomorrow.",
        "description": DESCRIPTION, "title": TITLE,
    });
    turn_of(vec![
        TurnBlock::text("Here is the second sheet."),
        TurnBlock::ToolCall {
            tool_name: "mcp__nostromo__nostromo_show_picture".into(),
            input_summary: TITLE.into(),
            input_full,
            tool_use_id: Some("toolu_01Pic".into()),
            target: None,
            ts: Some(at(20, 41, 6, 400)),
            parent_tool_use_id: None,
        },
        TurnBlock::ToolResult {
            content: result.to_string(),
            is_error: false,
            tool_use_id: Some("toolu_01Pic".into()),
            ts: Some(at(20, 41, 7, 120)),
            parent_tool_use_id: None,
        },
        note(),
        TurnBlock::text("Tap Show on your phone to see it."),
    ])
}

fn turns_frame(blocks_of: impl FnOnce() -> Vec<Turn>) -> Value {
    serde_json::to_value(ServerMsg::SessionTurns {
        tag: TAG.into(),
        turns: blocks_of(),
        host: Some(HOST.into()),
    })
    .unwrap()
}

fn data_frame(media_type: ImageMediaType, bytes: &[u8]) -> ServerMsg {
    ServerMsg::VisualData {
        host: Some(HOST.into()),
        tag: TAG.into(),
        visual_id: VISUAL_ID.into(),
        show_id: SHOW_ID.into(),
        media_type,
        width: 2,
        height: 2,
        data: base64::engine::general_purpose::STANDARD.encode(bytes),
    }
}

fn unavailable(reason: VisualUnavailableReason) -> ServerMsg {
    ServerMsg::VisualUnavailable {
        host: Some(HOST.into()),
        tag: TAG.into(),
        visual_id: VISUAL_ID.into(),
        show_id: SHOW_ID.into(),
        reason,
    }
}

fn decode(text: &str) -> ServerMsg {
    serde_json::from_str(text).expect("a frame this build decodes")
}

fn note_of(msg: ServerMsg) -> TurnBlock {
    match msg {
        ServerMsg::SessionTurns { mut turns, .. } => turns.remove(0).blocks.remove(0),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_welcome_lists_the_feature() {
    let welcome = ServerMsg::Welcome {
        protocol_version: PROTOCOL_VERSION,
        daemon_pid: 4242,
        features: ["hosts", "uplink", "act", FEATURE_AGENT_VISUALS]
            .map(String::from)
            .to_vec(),
        operator_nonce: None,
        enabled_agents: None,
        disabled_agents: None,
        seq_epoch: None,
        host: None,
    };
    let text = check_golden("welcome_with_feature.json", &welcome);
    assert!(text.contains("\"agent_visuals_v1\""));
    match decode(&text) {
        ServerMsg::Welcome { features, .. } => {
            assert!(features.iter().any(|f| f == FEATURE_AGENT_VISUALS))
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_turn_with_a_visual_note_is_pinned_and_holds_no_path() {
    let frame = ServerMsg::SessionTurns {
        tag: TAG.into(),
        turns: vec![the_turn()],
        host: Some(HOST.into()),
    };
    let text = check_golden("session_turns_with_visual.json", &frame);
    assert!(
        !text.contains("\"path\""),
        "no path in the call or the result"
    );
    match decode(&text) {
        ServerMsg::SessionTurns { turns, .. } => {
            let blocks = &turns[0].blocks;
            assert!(matches!(&blocks[2], TurnBlock::ToolResult { .. }));
            assert!(matches!(
                &blocks[3],
                TurnBlock::Note { note_kind: NoteKind::Visual, visual: Some(v), text, .. }
                    if *v == offer() && text == "Picture shown to devices: Icon candidates, sheet 2 of 3"
            ));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_live_delta_carries_the_note() {
    let frame = ServerMsg::SessionTurnDelta {
        tag: TAG.into(),
        delta: TurnDelta::BlockAppended {
            turn_id: "turn-7".into(),
            block: note(),
        },
        host: Some(HOST.into()),
    };
    let text = check_golden("turn_delta_visual_note.json", &frame);
    assert!(matches!(
        decode(&text),
        ServerMsg::SessionTurnDelta {
            delta: TurnDelta::BlockAppended {
                block: TurnBlock::Note {
                    visual: Some(_),
                    ..
                },
                ..
            },
            ..
        }
    ));
}

#[test]
fn a_newer_daemons_unknown_kind_decodes_with_its_extra_field_ignored() {
    let mut value = serde_json::to_value(note()).unwrap();
    value["visual"]["visual_kind"] = json!("chart_v9");
    value["visual"]["series"] = json!([]);
    let frame = turns_frame(|| vec![turn_of(vec![])]);
    let mut frame = frame;
    frame["turns"][0]["blocks"] = json!([value]);
    let text = check_golden("note_visual_unknown_kind.json", &frame);
    match note_of(decode(&text)) {
        TurnBlock::Note {
            note_kind: NoteKind::Visual,
            visual: Some(v),
            ..
        } => {
            assert_eq!(v.visual_kind, VisualKind::Unknown);
            assert_eq!(v.visual_id, VISUAL_ID);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_malformed_visual_decodes_as_a_plain_note() {
    let mut value = serde_json::to_value(note()).unwrap();
    value["visual"].as_object_mut().unwrap().remove("visual_id");
    let mut frame = turns_frame(|| vec![turn_of(vec![])]);
    frame["turns"][0]["blocks"] = json!([value]);
    let text = check_golden("note_visual_malformed.json", &frame);
    assert!(matches!(
        note_of(decode(&text)),
        TurnBlock::Note {
            note_kind: NoteKind::Visual,
            visual: None,
            ..
        }
    ));
}

#[test]
fn a_future_note_kind_decodes_and_is_a_marker() {
    let value = json!({
        "kind": "note", "note_kind": "something_new",
        "text": "Something this build has no name for", "ts": "2026-12-19T20:41:07.120Z"
    });
    let mut frame = turns_frame(|| vec![turn_of(vec![])]);
    frame["turns"][0]["blocks"] = json!([value]);
    let text = check_golden("note_kind_future.json", &frame);
    assert!(matches!(
        note_of(decode(&text)),
        TurnBlock::Note {
            note_kind: NoteKind::Unknown,
            visual: None,
            ..
        }
    ));
}

#[test]
fn the_show_request_is_pinned_and_round_trips() {
    let show = ClientMsg::VisualShow {
        host: Some(HOST.into()),
        tag: TAG.into(),
        visual_id: VISUAL_ID.into(),
        show_id: SHOW_ID.into(),
    };
    let text = check_golden("visual_show.json", &show);
    let decoded: ClientMsg = serde_json::from_str(&text).unwrap();
    assert_eq!(
        serde_json::to_value(&decoded).unwrap(),
        serde_json::from_str::<Value>(&text).unwrap()
    );
    // The host is the field a request without one leaves out.
    let none = ClientMsg::VisualShow {
        host: None,
        tag: TAG.into(),
        visual_id: VISUAL_ID.into(),
        show_id: SHOW_ID.into(),
    };
    assert!(serde_json::to_value(none).unwrap().get("host").is_none());
}

#[test]
fn the_pictures_are_real_two_by_two_files_the_primary_accepts() {
    let png = encoded(image::ImageFormat::Png);
    let jpeg = encoded(image::ImageFormat::Jpeg);
    assert_eq!(dimensions(ImageMediaType::Png, &png), Some((2, 2)));
    assert_eq!(dimensions(ImageMediaType::Jpeg, &jpeg), Some((2, 2)));
    // No EXIF in the JPEG: its only application segment is JFIF.
    assert!(!jpeg.windows(4).any(|w| w == b"Exif"));
    let png_text = check_golden(
        "visual_data_png.json",
        &data_frame(ImageMediaType::Png, &png),
    );
    let jpeg_text = check_golden(
        "visual_data_jpeg.json",
        &data_frame(ImageMediaType::Jpeg, &jpeg),
    );
    for (text, media, want) in [
        (png_text, ImageMediaType::Png, png),
        (jpeg_text, ImageMediaType::Jpeg, jpeg),
    ] {
        match decode(&text) {
            ServerMsg::VisualData {
                media_type,
                width,
                height,
                data,
                host,
                tag,
                visual_id,
                show_id,
            } => {
                assert_eq!((media_type, width, height), (media, 2, 2));
                assert_eq!(
                    base64::engine::general_purpose::STANDARD
                        .decode(data)
                        .unwrap(),
                    want
                );
                assert_eq!(
                    (
                        host.as_deref(),
                        tag.as_str(),
                        visual_id.as_str(),
                        show_id.as_str()
                    ),
                    (Some(HOST), TAG, VISUAL_ID, SHOW_ID)
                );
            }
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn every_reason_has_a_frame_and_a_newer_one_decodes_as_unknown() {
    for (name, reason) in [
        ("expired", VisualUnavailableReason::Expired),
        ("pictures_off", VisualUnavailableReason::PicturesOff),
        ("kept", VisualUnavailableReason::Kept),
        ("host_unreachable", VisualUnavailableReason::HostUnreachable),
        ("rate_limited", VisualUnavailableReason::RateLimited),
        ("not_on_this_mac", VisualUnavailableReason::NotOnThisMac),
        ("not_allowed", VisualUnavailableReason::NotAllowed),
    ] {
        let text = check_golden(
            &format!("visual_unavailable_{name}.json"),
            &unavailable(reason),
        );
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["reason"], name);
        assert!(
            matches!(decode(&text), ServerMsg::VisualUnavailable { reason: r, .. } if r == reason)
        );
    }
    // A reason from a newer daemon (the hand-built file keeps its own word).
    let mut future = serde_json::to_value(unavailable(VisualUnavailableReason::Expired)).unwrap();
    future["reason"] = json!("something_new");
    let text = check_golden("visual_unavailable_future.json", &future);
    assert!(matches!(
        decode(&text),
        ServerMsg::VisualUnavailable {
            reason: VisualUnavailableReason::Unknown,
            ..
        }
    ));
}

#[test]
fn nothing_is_left_in_the_fixture_folder_that_no_test_names() {
    let mut have: Vec<String> = std::fs::read_dir(fixture_path(""))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    have.sort();
    let mut want: Vec<String> = [
        "welcome_with_feature",
        "session_turns_with_visual",
        "turn_delta_visual_note",
        "note_visual_unknown_kind",
        "note_visual_malformed",
        "note_kind_future",
        "visual_show",
        "visual_data_png",
        "visual_data_jpeg",
        "visual_unavailable_expired",
        "visual_unavailable_pictures_off",
        "visual_unavailable_kept",
        "visual_unavailable_host_unreachable",
        "visual_unavailable_rate_limited",
        "visual_unavailable_not_on_this_mac",
        "visual_unavailable_not_allowed",
        "visual_unavailable_future",
    ]
    .iter()
    .map(|n| format!("{n}.json"))
    .collect();
    want.sort();
    assert_eq!(have, want);
}
