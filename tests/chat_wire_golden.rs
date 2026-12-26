//! The golden wire frames of the read-only focus chat.
//!
//! `tests/fixtures/hosts/chat/*.json` are the exact bytes serde produces for the
//! frames built below, by the real path: hostile input (secrets, huge outputs, a
//! long text) goes through the satellite's `Forwarder::reply`, which redacts,
//! caps and stamps it the way a routed `session_attach` answer is, and the
//! refusals come from `Forwarder::attach_refusal`. The Swift decode tests read
//! the same files, so they are never edited by hand: after an intended change to
//! the wire shape, regenerate them with
//!
//!   UPDATE_GOLDEN=1 cargo test --test chat_wire_golden
//!
//! and review the diff (the Swift side must still decode every file).
//!
//! Everything in the frames is a constant: no clock, no random, no file system.
//! Each frame is also held to what the primary requires of it: unchanged by
//! `chat_safe::is_chat_safe`, and delivered by `Router::accept_routed_reply`.

use std::path::PathBuf;
use std::time::Instant;

use chrono::{DateTime, TimeZone, Utc};
use nostromo::ipc::chat_safe::{
    is_chat_safe, CHAT_MAX_TURNS, TEXT_CAP, TOOL_INPUT_CAP, TOOL_OUTPUT_CAP,
};
use nostromo::ipc::devices::Egress;
use nostromo::ipc::peer::SensitiveTags;
use nostromo::ipc::protocol::{
    AttachRefusal, ClientMsg, FocusMeta, HostUnavailableReason, ServerMsg,
};
use nostromo::ipc::router::{Routed, Router, SatelliteRecord};
use nostromo::ipc::stream_json::{
    AskOption, CompactInfo, ResultSummary, Turn, TurnBlock, TurnDelta, TurnOrigin,
};
use nostromo::ipc::uplink::Forwarder;
use nostromo::ipc::uplink_wire::UplinkFrame;
use serde_json::{json, Value};

const HOST: &str = "studio";
const TAG: &str = "cody-1";
const GH: &str = "ghp_a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8";
const AWS: &str = "AKIAQ3EGRKDZW4XVNP5T";
const READ_PATH: &str = "/Users/hammer/code/blog/src/lib.rs";

const SESSION_TURNS: &str = "session_turns.personal.json";
const TURN_STARTED: &str = "session_turn_delta.turn_started.personal.json";
const BLOCK_APPENDED: &str = "session_turn_delta.block_appended.personal.json";
const TURN_COMPLETED: &str = "session_turn_delta.turn_completed.personal.json";
const TURN_ORIGIN: &str = "session_turn_origin.personal.json";
const REFUSED_STAYS: &str = "session_attach_refused.stays_on_host.json";
const REFUSED_BUSY: &str = "session_attach_refused.busy.json";
const REFUSED_RESYNC: &str = "session_attach_refused.resync.json";
const HOST_UNAVAILABLE: &str = "host_unavailable.egress_metadata.json";

/// Frames a satellite answers a routed attach with, in the order they are
/// listed above, then the one the primary writes itself.
const TRANSCRIPT_FILES: [&str; 5] = [
    SESSION_TURNS,
    TURN_STARTED,
    BLOCK_APPENDED,
    TURN_COMPLETED,
    TURN_ORIGIN,
];
const REFUSAL_FILES: [&str; 3] = [REFUSED_STAYS, REFUSED_BUSY, REFUSED_RESYNC];

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/hosts/chat")
        .join(name)
}

fn at(h: u32, m: u32, s: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 28, h, m, s).unwrap()
}

// ── the satellite's side ──────────────────────────────────────────────────────

fn focus(tag: &str, path: &str) -> FocusMeta {
    serde_json::from_value(json!({
        "tag": tag, "display_name": "Cody on the blog", "agent_name": "cody",
        "is_built_in": false, "project_path": path,
    }))
    .unwrap()
}

/// The satellite `studio`, personal, with one shareable focus.
fn forwarder() -> Forwarder {
    let mut f = Forwarder::new(
        HOST.into(),
        Egress::Personal,
        [7u8; 32],
        SensitiveTags::in_memory(),
        vec!["admin-portal".into(), "referral-monitor".into()],
        None,
    );
    f.refresh_registry(&[focus(TAG, "/code/blog")]);
    f
}

/// What the satellite would send up for `msg`: through `Forwarder::reply`.
fn replied(msg: ServerMsg) -> ServerMsg {
    forwarder()
        .reply(msg)
        .expect("the satellite answers a transcript of a shareable focus")
}

/// `n` bytes of constant, secret-free text.
fn filler(n: usize) -> String {
    let mut out = String::with_capacity(n + 64);
    let mut i = 0;
    while out.len() < n {
        out.push_str(&format!(
            "line {i:05}: the quick brown fox jumps over the lazy dog\n"
        ));
        i += 1;
    }
    out
}

fn turn(id: &str, user_input: &str, blocks: Vec<TurnBlock>, is_complete: bool) -> Turn {
    Turn {
        id: id.into(),
        user_input: user_input.into(),
        timestamp: Some("2026-11-28T12:00:00.000Z".into()),
        blocks,
        is_complete,
        origin: None,
        user_parts: Vec::new(),
        sent_from: None,
        image_count: 0,
    }
}

fn text(t: &str) -> TurnBlock {
    TurnBlock::text(t)
}

fn call(id: &str, name: &str, summary: &str, input: &str, target: Option<&str>) -> TurnBlock {
    TurnBlock::ToolCall {
        tool_name: name.into(),
        input_summary: summary.into(),
        input_full: input.into(),
        tool_use_id: Some(id.into()),
        target: target.map(str::to_owned),
        ts: Some(at(12, 0, 5)),
        parent_tool_use_id: None,
    }
}

fn result(id: &str, content: &str, is_error: bool) -> TurnBlock {
    TurnBlock::ToolResult {
        content: content.into(),
        is_error,
        tool_use_id: Some(id.into()),
        ts: Some(at(12, 0, 9)),
        parent_tool_use_id: None,
    }
}

/// The snapshot as the daemon holds it: three turns, every hostile shape.
fn hostile_turns() -> ServerMsg {
    let mut merged = turn(
        "t3",
        "Which one should I pick?\n\nAlso the second option please.",
        vec![
            TurnBlock::AskQuestion {
                question: "Which deploy target?".into(),
                header: "Target".into(),
                options: vec![
                    AskOption {
                        label: "staging".into(),
                        description: "Safe to break".into(),
                        recommended: true,
                    },
                    AskOption {
                        label: "production".into(),
                        description: "Customers see it".into(),
                        recommended: false,
                    },
                ],
                multi_select: false,
                tool_use_id: Some("toolu_ask".into()),
            },
            text(&format!(
                "A very long explanation. {}",
                filler(TEXT_CAP + 4096)
            )),
        ],
        false,
    );
    merged.user_parts = vec![
        "Which one should I pick?".into(),
        "Also the second option please.".into(),
    ];
    ServerMsg::SessionTurns {
        tag: TAG.into(),
        turns: vec![
            turn(
                "t1",
                &format!("Please deploy the blog (token {GH})."),
                vec![
                    text(&format!("I found the deploy key {GH} in the environment.")),
                    call(
                        "toolu_b1",
                        "Bash",
                        "deploy --password hunter2",
                        "{\n  \"command\": \"deploy --password hunter2\",\n  \"description\": \"Deploy the blog\"\n}",
                        None,
                    ),
                    result(
                        "toolu_b1",
                        &format!("login failed for {AWS}\npassword=hunter2xyz was rejected"),
                        true,
                    ),
                ],
                true,
            ),
            turn(
                "t2",
                "Show me the file and the build log.",
                vec![
                    call(
                        "toolu_r1",
                        "Read",
                        "Read lib.rs",
                        &format!("{{\n  \"file_path\": \"{READ_PATH}\"\n}}"),
                        Some(READ_PATH),
                    ),
                    result("toolu_r1", "pub fn main() {}\n", false),
                    call(
                        "toolu_b2",
                        "Bash",
                        "cargo build",
                        "{\n  \"command\": \"cargo build\"\n}",
                        None,
                    ),
                    result("toolu_b2", &filler(300 * 1024), false),
                ],
                true,
            ),
            merged,
        ],
        host: None,
    }
}

fn hostile_delta(delta: TurnDelta) -> ServerMsg {
    ServerMsg::SessionTurnDelta {
        tag: TAG.into(),
        delta,
        host: None,
    }
}

/// Every frame, by file name, as the satellite sends it up (the transcript
/// ones) or the primary writes it (the last).
fn frames() -> Vec<(&'static str, ServerMsg)> {
    let started = hostile_delta(TurnDelta::TurnStarted {
        turn: turn("t4", &format!("Rotate the key {GH} now."), vec![], false),
    });
    let appended = hostile_delta(TurnDelta::BlockAppended {
        turn_id: "t4".into(),
        block: result("toolu_b3", &format!("export AWS_KEY={AWS}\ndone"), false),
    });
    let completed = hostile_delta(TurnDelta::TurnCompleted {
        turn_id: "t4".into(),
        summary: ResultSummary {
            duration_ms: 12_345,
            cost_usd: 0.0421,
            is_error: false,
            interrupted: false,
            budget_exhausted: false,
        },
        context_tokens: Some(48_210),
    });
    let origin = ServerMsg::SessionTurnOrigin {
        tag: TAG.into(),
        turn_id: "t4".into(),
        origin: TurnOrigin::LocalCommand {
            command: "/compact".into(),
            args: String::new(),
            output: format!("Compacted. Your key was {GH}."),
            stream: "stdout".into(),
            truncated: false,
            compact: Some(CompactInfo {
                pre_tokens: Some(120_000),
                post_tokens: Some(18_000),
                failed: false,
                error: None,
            }),
        },
        host: None,
    };
    let refusal = |reason| {
        forwarder()
            .attach_refusal(TAG, reason)
            .expect("a personal satellite refuses an attach in a typed way")
    };
    vec![
        (SESSION_TURNS, replied(hostile_turns())),
        (TURN_STARTED, replied(started)),
        (BLOCK_APPENDED, replied(appended)),
        (TURN_COMPLETED, replied(completed)),
        (TURN_ORIGIN, replied(origin)),
        (REFUSED_STAYS, refusal(AttachRefusal::StaysOnHost)),
        (REFUSED_BUSY, refusal(AttachRefusal::Busy)),
        (REFUSED_RESYNC, refusal(AttachRefusal::Resync)),
        (
            HOST_UNAVAILABLE,
            ServerMsg::HostUnavailable {
                host: "kobe".into(),
                reason: HostUnavailableReason::EgressMetadata,
            },
        ),
    ]
}

fn frame(name: &str) -> ServerMsg {
    frames()
        .into_iter()
        .find(|(n, _)| *n == name)
        .unwrap_or_else(|| panic!("no frame named {name}"))
        .1
}

/// Pretty JSON with a trailing newline: the committed form.
fn rendered(msg: &ServerMsg) -> String {
    let mut text = serde_json::to_string_pretty(msg).expect("serialise");
    text.push('\n');
    text
}

fn golden_text(name: &str) -> String {
    std::fs::read_to_string(fixture_path(name)).unwrap_or_else(|e| {
        panic!("{name} is missing ({e}); generate it with UPDATE_GOLDEN=1 cargo test --test chat_wire_golden")
    })
}

// ── the files ─────────────────────────────────────────────────────────────────

#[test]
fn the_chat_frames_match_the_committed_golden_files_byte_for_byte() {
    let update = std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1");
    for (name, msg) in frames() {
        let want = rendered(&msg);
        let path = fixture_path(name);
        if update {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &want).unwrap_or_else(|e| panic!("write {path:?}: {e}"));
            continue;
        }
        let have = golden_text(name);
        assert!(
            have == want,
            "{name} no longer matches what the daemon serialises. If the wire change is \
             intended, regenerate with UPDATE_GOLDEN=1 cargo test --test chat_wire_golden and \
             check the Swift decode tests still pass.\n--- committed ({} bytes) vs produced ({} \
             bytes)",
            have.len(),
            want.len()
        );
    }
}

#[test]
fn every_golden_file_decodes_and_reencodes_identically() {
    for (name, _) in frames() {
        let have = golden_text(name);
        let msg: ServerMsg = serde_json::from_str(&have)
            .unwrap_or_else(|e| panic!("{name} does not decode as a ServerMsg: {e}"));
        assert_eq!(
            rendered(&msg),
            have,
            "{name} does not re-encode identically"
        );
    }
}

#[test]
fn the_wire_names_a_swift_client_decodes_by_are_the_ones_the_files_carry() {
    let types: Vec<(&str, String)> = frames()
        .into_iter()
        .map(|(n, m)| {
            (
                n,
                serde_json::to_value(&m).unwrap()["type"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            )
        })
        .collect();
    let want = [
        (SESSION_TURNS, "session_turns"),
        (TURN_STARTED, "session_turn_delta"),
        (BLOCK_APPENDED, "session_turn_delta"),
        (TURN_COMPLETED, "session_turn_delta"),
        (TURN_ORIGIN, "session_turn_origin"),
        (REFUSED_STAYS, "session_attach_refused"),
        (REFUSED_BUSY, "session_attach_refused"),
        (REFUSED_RESYNC, "session_attach_refused"),
        (HOST_UNAVAILABLE, "host_unavailable"),
    ];
    for ((name, got), (want_name, want_type)) in types.iter().zip(want) {
        assert_eq!((*name, got.as_str()), (want_name, want_type));
    }
    for (file, reason) in [
        (REFUSED_STAYS, "stays_on_host"),
        (REFUSED_BUSY, "busy"),
        (REFUSED_RESYNC, "resync"),
    ] {
        let v = serde_json::to_value(frame(file)).unwrap();
        assert_eq!(
            v,
            json!({"type": "session_attach_refused", "tag": TAG, "host": HOST, "reason": reason})
        );
    }
    assert_eq!(
        serde_json::to_value(frame(HOST_UNAVAILABLE)).unwrap(),
        json!({"type": "host_unavailable", "host": "kobe", "reason": "egress_metadata"})
    );
    // Every transcript frame names the satellite it came from.
    for file in TRANSCRIPT_FILES {
        assert_eq!(
            serde_json::to_value(frame(file)).unwrap()["host"],
            json!(HOST),
            "{file}"
        );
    }
}

// ── what the frames hold ──────────────────────────────────────────────────────

fn block_values(msg: &ServerMsg) -> Vec<Value> {
    let v = serde_json::to_value(msg).unwrap();
    v["turns"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|t| t["blocks"].as_array().unwrap().clone())
        .collect()
}

#[test]
fn the_snapshot_is_redacted_capped_and_says_where_the_rest_is() {
    let msg = frame(SESSION_TURNS);
    let json = serde_json::to_string(&msg).unwrap();
    for leak in ["ghp_", "a1B2c3D4e5F6", "hunter2", "AKIA"] {
        assert!(!json.contains(leak), "{leak} is in the golden snapshot");
    }
    assert!(json.contains("[redacted: "), "redaction is visible");

    let ServerMsg::SessionTurns { turns, host, .. } = &msg else {
        panic!("{msg:?}")
    };
    assert_eq!(host.as_deref(), Some(HOST));
    assert_eq!(turns.len(), 3, "all three turns are kept");
    assert!(turns.len() <= CHAT_MAX_TURNS);
    assert_eq!(
        turns[2].user_parts.len(),
        2,
        "the split of a merged message is kept"
    );

    let blocks = turns.iter().flat_map(|t| &t.blocks).collect::<Vec<_>>();
    // The failed Bash result keeps its (redacted) output.
    assert!(blocks.iter().any(|b| matches!(
        b,
        TurnBlock::ToolResult { content, is_error: true, .. }
            if content.contains("[redacted: ")
    )));
    // The Bash input, summary and full, is redacted.
    assert!(blocks.iter().any(|b| matches!(
        b,
        TurnBlock::ToolCall { input_summary, input_full, .. }
            if input_summary.contains("[redacted: ") && input_full.contains("[redacted: ")
    )));
    // The big result is cut at 16 KiB and says so; the small one is whole.
    assert!(blocks.iter().any(|b| matches!(
        b,
        TurnBlock::ToolResult { content, .. }
            if content.len() <= TOOL_OUTPUT_CAP
                && content.len() > TOOL_OUTPUT_CAP - 256
                && content.ends_with("\n[truncated, full output on studio]")
    )));
    assert!(blocks.iter().any(|b| matches!(
        b,
        TurnBlock::ToolResult { content, .. } if content == "pub fn main() {}\n"
    )));
    // The long text is cut with its own marker.
    assert!(blocks.iter().any(|b| matches!(
        b,
        TurnBlock::Text { text, .. }
            if text.len() <= TEXT_CAP && text.ends_with("\n[truncated: the rest is on studio]")
    )));
    // The Read keeps its full path as `target`.
    assert!(blocks.iter().any(|b| matches!(
        b,
        TurnBlock::ToolCall { target: Some(t), .. } if t == READ_PATH
    )));
    // The recommended option survives.
    assert!(blocks.iter().any(|b| matches!(
        b,
        TurnBlock::AskQuestion { options, .. } if options.iter().any(|o| o.recommended)
    )));
    // No tool input is over its cap.
    assert!(block_values(&msg).iter().all(|b| {
        b["input_full"]
            .as_str()
            .is_none_or(|s| s.len() <= TOOL_INPUT_CAP)
    }));
}

#[test]
fn the_other_transcript_frames_hold_no_secret() {
    for file in [TURN_STARTED, BLOCK_APPENDED, TURN_COMPLETED, TURN_ORIGIN] {
        let json = serde_json::to_string(&frame(file)).unwrap();
        for leak in ["ghp_", "a1B2c3D4e5F6", "hunter2", "AKIA"] {
            assert!(!json.contains(leak), "{leak} is in {file}");
        }
    }
    for file in [TURN_STARTED, BLOCK_APPENDED, TURN_ORIGIN] {
        assert!(
            serde_json::to_string(&frame(file))
                .unwrap()
                .contains("[redacted: "),
            "{file} shows its redaction"
        );
    }
}

// ── what the primary requires of them ─────────────────────────────────────────

/// A primary with `studio` connected and one outstanding attach for `TAG`, the
/// frame `msg` offered as its answer: what the requester was sent, if anything.
fn through_the_primary(msg: &ServerMsg) -> Result<Value, String> {
    let router = Router::new();
    let (host_tx, mut host_rx) = tokio::sync::mpsc::unbounded_channel::<UplinkFrame>();
    router.register(HOST, Egress::Personal, host_tx);
    // The host has published the focus (a phone lists it before attaching).
    router.observe_published(
        HOST,
        &ServerMsg::FocusCreated {
            meta: focus(TAG, "/code/blog"),
            host: Some(HOST.into()),
        },
    );
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ServerMsg>();
    let routed = router.route(
        HOST,
        ClientMsg::SessionAttach {
            tag: TAG.into(),
            host: Some(HOST.into()),
            approval_cards: false,
        },
        &tx,
        "phone-1",
        Instant::now(),
    );
    assert_eq!(routed, Routed::Sent);
    let id = match host_rx.try_recv() {
        Ok(UplinkFrame::Request { id, .. }) => id,
        other => panic!("the attach was not sent down: {other:?}"),
    };
    let record = SatelliteRecord {
        name: HOST.into(),
        egress: Egress::Personal,
    };
    router
        .accept_routed_reply(
            &record,
            &id,
            msg.clone(),
            &SensitiveTags::in_memory(),
            Instant::now(),
        )
        .map_err(|why| format!("{why:?}"))?;
    let delivered = rx.try_recv().map_err(|e| format!("not delivered: {e:?}"))?;
    Ok(serde_json::to_value(delivered).unwrap())
}

#[test]
fn every_frame_a_satellite_sends_is_chat_safe_and_delivered_unchanged_by_the_primary() {
    for file in TRANSCRIPT_FILES.into_iter().chain(REFUSAL_FILES) {
        let msg = frame(file);
        assert!(
            is_chat_safe(&msg, HOST),
            "{file} would be changed by the chat-safe trimming"
        );
        let delivered = through_the_primary(&msg)
            .unwrap_or_else(|why| panic!("the primary dropped {file}: {why}"));
        assert_eq!(
            delivered,
            serde_json::to_value(&msg).unwrap(),
            "{file} reached the phone changed"
        );
    }
}

#[test]
fn a_frame_that_was_not_trimmed_is_not_delivered() {
    // The same snapshot, as the daemon holds it (secrets, 300 KiB output): the
    // primary refuses it, which is why the files above are the trimmed ones.
    let ServerMsg::SessionTurns { tag, turns, .. } = hostile_turns() else {
        unreachable!()
    };
    let raw = ServerMsg::SessionTurns {
        tag,
        turns,
        host: Some(HOST.into()),
    };
    assert!(!is_chat_safe(&raw, HOST));
    assert!(through_the_primary(&raw).is_err());
}
