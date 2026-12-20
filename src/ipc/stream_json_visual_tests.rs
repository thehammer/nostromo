//! The offer note of agent visuals: derived from a successful picture tool
//! result, right after it, the same live and rebuilt, and from nothing else.

use super::*;
use serde_json::{json, Value};

const VISUAL_ID: &str = "v_3q2LxV0dQ6m8f1Zt4bKc9A";
const TOOL: &str = "mcp__nostromo__nostromo_show_picture";

fn prompt() -> String {
    json!({"type": "user", "isReplay": true, "timestamp": "2026-12-19T20:41:00.000Z",
           "message": {"role": "user", "content": "show me"}})
    .to_string()
}

fn call(tool: &str, id: &str, parent: Option<&str>) -> String {
    let mut v = json!({"type": "assistant", "timestamp": "2026-12-19T20:41:05.000Z",
        "message": {"role": "assistant", "content": [{"type": "tool_use", "id": id, "name": tool,
            "input": {"path": "/tmp/CANARY-pic.png", "description": "d", "title": "Sheet"}}]}});
    if let Some(p) = parent {
        v["parent_tool_use_id"] = json!(p);
    }
    v.to_string()
}

fn result(id: &str, content: &str, is_error: bool) -> String {
    json!({"type": "user", "timestamp": "2026-12-19T20:41:07.120Z",
        "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": id,
            "content": content, "is_error": is_error}]}})
    .to_string()
}

fn success() -> Value {
    json!({"ok": true, "visual_id": VISUAL_ID, "width": 1600, "height": 1000, "bytes": 419840,
        "media_type": "image/jpeg", "expires_at": "2026-12-20T20:41:07Z",
        "message": "Offered.", "description": "Twelve icons", "title": "Sheet"})
}

fn ingest(lines: &[String], live: bool) -> Vec<Turn> {
    let mut t = SessionTranscript::new();
    t.set_live(live);
    for l in lines {
        t.ingest_line(l);
    }
    t.snapshot()
}

fn visual_notes(turns: &[Turn]) -> Vec<&TurnBlock> {
    turns
        .iter()
        .flat_map(|t| t.blocks.iter())
        .filter(|b| {
            matches!(
                b,
                TurnBlock::Note {
                    note_kind: NoteKind::Visual,
                    ..
                }
            )
        })
        .collect()
}

#[test]
fn a_successful_picture_result_is_followed_by_one_visual_note() {
    for tool in [
        "nostromo.show_picture",
        TOOL,
        "mcp__nostromo__nostromo.show_picture",
    ] {
        let lines = [
            prompt(),
            call(tool, "t1", None),
            result("t1", &success().to_string(), false),
        ];
        let turns = ingest(&lines, false);
        let blocks = &turns[0].blocks;
        let at = blocks
            .iter()
            .position(|b| matches!(b, TurnBlock::ToolResult { .. }))
            .unwrap();
        match &blocks[at + 1] {
            TurnBlock::Note {
                note_kind: NoteKind::Visual,
                text,
                ts,
                visual: Some(offer),
            } => {
                assert_eq!(text, "Picture shown to devices: Sheet");
                assert_eq!(ts.to_rfc3339(), "2026-12-19T20:41:07.120+00:00");
                assert_eq!(offer.visual_id, VISUAL_ID);
                assert_eq!(offer.description, "Twelve icons");
                assert_eq!(offer.title.as_deref(), Some("Sheet"));
            }
            other => panic!("expected the visual note, got {other:?}"),
        }
        assert_eq!(visual_notes(&turns).len(), 1, "{tool}");
    }
}

#[test]
fn a_note_without_a_title_says_picture() {
    let mut ok = success();
    ok.as_object_mut().unwrap().remove("title");
    let lines = [
        prompt(),
        call(TOOL, "t1", None),
        result("t1", &ok.to_string(), false),
    ];
    let turns = ingest(&lines, false);
    match visual_notes(&turns)[0] {
        TurnBlock::Note { text, .. } => assert_eq!(text, "Picture shown to devices: Picture"),
        _ => unreachable!(),
    }
}

#[test]
fn live_and_rebuilt_transcripts_are_equal_and_the_delta_follows_the_result() {
    let lines = [
        prompt(),
        call(TOOL, "t1", None),
        result("t1", &success().to_string(), false),
    ];
    let mut live = SessionTranscript::new();
    live.set_live(true);
    let mut deltas = Vec::new();
    for l in &lines {
        deltas.extend(live.ingest_line(l));
    }
    let rebuilt = ingest(&lines, false);
    assert_eq!(live.snapshot(), rebuilt);
    let appended: Vec<&TurnBlock> = deltas
        .iter()
        .filter_map(|d| match d {
            TurnDelta::BlockAppended { block, .. } => Some(block),
            _ => None,
        })
        .collect();
    let n = appended.len();
    assert!(matches!(appended[n - 2], TurnBlock::ToolResult { .. }));
    assert!(matches!(
        appended[n - 1],
        TurnBlock::Note {
            note_kind: NoteKind::Visual,
            ..
        }
    ));
}

#[test]
fn a_subagents_picture_call_gives_a_top_level_note() {
    let lines = [
        prompt(),
        call(TOOL, "t1", Some("toolu_parent")),
        result("t1", &success().to_string(), false),
    ];
    let turns = ingest(&lines, false);
    match visual_notes(&turns)[0] {
        TurnBlock::Note { visual, .. } => assert!(visual.is_some()),
        _ => unreachable!(),
    }
}

#[test]
fn nothing_else_gives_a_note() {
    let refusal = json!({"ok": false, "error": "path_not_allowed", "detail": "x"}).to_string();
    let mut over = success();
    over["width"] = json!(4096);
    let mut no_description = success();
    no_description["description"] = json!("");
    let mut bad_id = success();
    bad_id["visual_id"] = json!("v_short");
    let mut bad_media = success();
    bad_media["media_type"] = json!("image/gif");
    let mut bad_expiry = success();
    bad_expiry["expires_at"] = json!("tomorrow");
    let cases: Vec<(&str, String, bool)> = vec![
        (TOOL, success().to_string(), true),
        (TOOL, refusal, false),
        ("Bash", success().to_string(), false),
        ("mcp__other__tool", success().to_string(), false),
        (TOOL, "not json at all".to_string(), false),
        (TOOL, "[]".to_string(), false),
        (TOOL, over.to_string(), false),
        (TOOL, no_description.to_string(), false),
        (TOOL, bad_id.to_string(), false),
        (TOOL, bad_media.to_string(), false),
        (TOOL, bad_expiry.to_string(), false),
    ];
    for (tool, content, is_error) in cases {
        let lines = [
            prompt(),
            call(tool, "t1", None),
            result("t1", &content, is_error),
        ];
        assert!(
            visual_notes(&ingest(&lines, false)).is_empty(),
            "{tool} {content}"
        );
    }
    // A result whose call was never seen.
    let lines = [prompt(), result("unknown", &success().to_string(), false)];
    assert!(visual_notes(&ingest(&lines, false)).is_empty());
}

#[test]
fn the_note_is_never_read_back_from_the_ledger() {
    use crate::model::notes::LedgerNote;
    let lines = [
        prompt(),
        call(TOOL, "t1", None),
        result("t1", &success().to_string(), false),
    ];
    let mut t = SessionTranscript::new();
    for l in &lines {
        t.ingest_line(l);
    }
    let before = t.snapshot();
    let ledger: Vec<LedgerNote> = [NoteKind::Visual, NoteKind::Unknown]
        .into_iter()
        .map(|kind| LedgerNote {
            after_prompt: 1,
            kind,
            text: "ghost".into(),
            ts: chrono::Utc::now(),
            device_kind: None,
        })
        .collect();
    t.merge_ledger_notes(&ledger);
    assert_eq!(t.snapshot(), before);
}

#[test]
fn a_visual_that_does_not_decode_is_a_plain_note_and_an_unknown_kind_keeps_its_fields() {
    let malformed: TurnBlock = serde_json::from_value(json!({
        "kind": "note", "note_kind": "visual", "text": "t", "ts": "2026-12-19T20:41:07Z",
        "visual": {"visual_kind": "picture"}
    }))
    .unwrap();
    assert!(matches!(malformed, TurnBlock::Note { visual: None, .. }));
    let future: TurnBlock = serde_json::from_value(json!({
        "kind": "note", "note_kind": "something_new", "text": "t", "ts": "2026-12-19T20:41:07Z"
    }))
    .unwrap();
    assert!(matches!(
        future,
        TurnBlock::Note {
            note_kind: NoteKind::Unknown,
            ..
        }
    ));
    // An ordinary note serialises without a `visual` key.
    let plain = serde_json::to_value(TurnBlock::Note {
        note_kind: NoteKind::ModelChanged,
        text: "x".into(),
        ts: chrono::Utc::now(),
        visual: None,
    })
    .unwrap();
    assert!(plain.get("visual").is_none());
}
