//! Tokyo (the Linux primary) and the `[device_sharing]` key: a session hosted on
//! the primary itself, marked sensitive, is read by the owner's paired device
//! only when the owner's rules open it, and by no one else.
//!
//! One primary (the ws rig: Unix socket, TCP listener, WebSocket listener) runs
//! a hermetic fake `claude` as sessions of its own. Each scenario writes a
//! **unique canary**, assembled at run time, into a session's transcript and
//! asks one question about one channel:
//!
//! * (a) key off: a marked session's canary never reaches the paired device;
//! * (b) key on, work-item mark: the paired device attaches and reads it, redacted
//!   and capped (a secret never reaches it, at most 20 turns, a local peer is
//!   still sent everything); a TCP peer on the same primary is still refused and
//!   never reads it;
//! * (c) key on, remote-shell mark or a held session: refused, no canary, and a
//!   remote follow on an open session cuts the device off;
//! * (d) the seven built-in tags, and a custom tag running a built-in agent, are
//!   refused key on or off, for attach, activity and model reads, while the
//!   dedicated tabs' frames still flow;
//! * (e) key on: `SessionSend` from the paired device is still refused (Tokyo
//!   offers a device no way to write to its own sessions);
//! * (g) a refused attach is answered with the typed `session_attach_refused`
//!   (the reason a device may be told, never shareable, by tag or opaque id);
//! * (h) a session that becomes withheld while attached ends the device's read;
//! * (i) protected repos do not apply to a primary-hosted session (operator
//!   decision 2026-12-06); pane frames reach the device unchanged.
//!
//! A refused attach is `SessionAttachRefused`; a refused activity, model or send
//! read is the generic `requires_secure_connection` error.
//!
//! (f), that the primary's ingest of a satellite's frames still uses the raw
//! registry, is a unit test in `src/ipc/router.rs`.

#![recursion_limit = "512"]
#![allow(clippy::type_complexity, clippy::result_large_err, dead_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::Utc;
use nostromo::ipc::chat_safe::{is_chat_safe, CHAT_MAX_TURNS};
use nostromo::ipc::device_sharing::{KeptWire, MarkCode, MarkReason};
use nostromo::ipc::peer::SensitiveTags;
use nostromo::ipc::protocol::{AttachRefusal, ClientMsg, FocusMeta, ServerMsg};
use nostromo::ipc::session_manager::CLAUDE_BIN_ENV;
use nostromo::ipc::stream_json::TurnDelta;
use serde_json::{json, Value};

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;

const FAKE_CLI: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/support/fake_claude_perm.py"
);

static LINES: AtomicU64 = AtomicU64::new(1);

fn uid() -> String {
    format!(
        "00000000-0000-4000-8000-{:012}",
        LINES.fetch_add(1, Ordering::SeqCst)
    )
}

const STAMP: &str = "2026-12-05T12:00:00.000Z";

fn assistant_line(content: Value) -> Value {
    json!({
        "type": "assistant",
        "message": {
            "id": format!("msg_{}", uid()), "type": "message", "role": "assistant",
            "model": "claude-haiku-4-5", "content": content, "stop_reason": null,
            "stop_sequence": null, "usage": {"input_tokens": 10, "output_tokens": 5},
        },
        "parent_tool_use_id": null, "session_id": "fake-session", "uuid": uid(),
        "timestamp": STAMP,
    })
}

/// A canary assembled at run time: the literal is nowhere in this file.
fn canary(kind: &str) -> String {
    format!("{kind}{}", &uuid::Uuid::new_v4().simple().to_string()[..10])
}

fn is_turn_completed(m: &ServerMsg) -> bool {
    matches!(
        m,
        ServerMsg::SessionTurnDelta {
            delta: TurnDelta::TurnCompleted { .. },
            ..
        }
    )
}

fn is_snapshot(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::SessionTurns { .. })
}

/// The typed answer to a refused attach, and nothing else.
fn is_refusal(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::SessionAttachRefused { .. })
}

/// The generic refusal a read or a send that is not an attach gets.
fn is_generic_refusal(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::Error { message } if message.starts_with("requires_secure_connection"))
}

/// A refusal of either kind (a TCP peer is not a paired device: its attach is
/// refused as it always was).
fn is_any_refusal(m: &ServerMsg) -> bool {
    is_refusal(m) || is_generic_refusal(m)
}

fn is_refusal_of(tag: &str) -> impl Fn(&ServerMsg) -> bool + '_ {
    move |m| matches!(m, ServerMsg::SessionAttachRefused { tag: t, .. } if t == tag)
}

/// The parts of a `SessionAttachRefused`.
fn refusal_parts(m: &ServerMsg) -> (String, Option<String>, AttachRefusal, Option<KeptWire>) {
    match m {
        ServerMsg::SessionAttachRefused {
            tag,
            host,
            reason,
            kept,
        } => (tag.clone(), host.clone(), *reason, kept.clone()),
        other => panic!("not a refusal: {other:?}"),
    }
}

fn is_conversation(m: &ServerMsg) -> bool {
    matches!(
        m,
        ServerMsg::SessionTurns { .. }
            | ServerMsg::SessionTurnDelta { .. }
            | ServerMsg::SessionTurnOrigin { .. }
    )
}

fn conversation_tag(m: &ServerMsg) -> Option<&str> {
    match m {
        ServerMsg::SessionTurns { tag, .. }
        | ServerMsg::SessionTurnDelta { tag, .. }
        | ServerMsg::SessionTurnOrigin { tag, .. } => Some(tag),
        _ => None,
    }
}

/// Every frame the connection has been sent, decoded from its raw JSON.
fn frames(conn: &Conn) -> Vec<ServerMsg> {
    conn.raw
        .iter()
        .map(|r| serde_json::from_str(r).expect("a frame"))
        .collect()
}

/// The host a truncation marker in `raw` names, else "local": the host a frame
/// was trimmed for (the markers are the only place `chat_safe` writes it).
fn marker_host(raw: &str) -> String {
    for needle in ["[truncated: the rest is on ", "[truncated, full output on "] {
        if let Some(i) = raw.find(needle) {
            let rest = &raw[i + needle.len()..];
            if let Some(j) = rest.find(']') {
                return rest[..j].to_string();
            }
        }
    }
    "local".into()
}

fn work_item_now() -> MarkReason {
    MarkReason::new(MarkCode::WorkItem, Utc::now())
}

fn remote_shell_now() -> MarkReason {
    MarkReason::remote_shell(Some("production".into()), Utc::now())
}

fn tag_of(m: &ServerMsg) -> Option<&str> {
    match m {
        ServerMsg::SessionTurnDelta { tag, .. } => Some(tag),
        _ => None,
    }
}

fn cue(tag: &str, file: &Path) -> ClientMsg {
    ClientMsg::SessionSend {
        tag: tag.into(),
        text: format!("TRANSCRIPT:{}", file.display()),
        images: Vec::new(),
        client_ref: None,
    }
}

fn assert_clean(who: &str, conn: &Conn, canaries: &[&str]) {
    let joined = conn.raw.join("\n");
    for c in canaries {
        assert!(!joined.contains(c), "{who} was sent {c}: {joined}");
    }
}

/// A primary hosting sessions of its own, a paired phone, a TCP peer and the
/// local driver that feeds the sessions.
struct Tokyo {
    phone: Conn,
    tcp: Conn,
    driver: Conn,
    primary: Rig,
    work: PathBuf,
}

fn start_fake_sessions(primary: &Rig, sessions: &[(&str, &str)]) {
    start_fake_sessions_in(primary, sessions, None)
}

/// The sessions run in `<tmp>/work`, or in `<tmp>/work/<subdir>`.
fn start_fake_sessions_in(primary: &Rig, sessions: &[(&str, &str)], subdir: Option<&str>) {
    use std::os::unix::fs::PermissionsExt;
    let fake_dir = primary.tmp.path().join("fake");
    std::fs::create_dir_all(&fake_dir).unwrap();
    let wrapper = fake_dir.join("claude");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nFAKE_CLAUDE_LOG_DIR='{}' exec python3 -I '{FAKE_CLI}' \"$@\"\n",
            fake_dir.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var(CLAUDE_BIN_ENV, &wrapper);
    let work = primary.tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let cwd = match subdir {
        Some(sub) => work.join(sub),
        None => work.clone(),
    };
    std::fs::create_dir_all(&cwd).unwrap();
    for (tag, agent) in sessions {
        primary
            .session_mgr
            .lock()
            .unwrap()
            .spawn_session(
                (*tag).into(),
                (*agent).into(),
                "View".into(),
                Some(cwd.clone()),
                None,
                false,
            )
            .expect("the session starts");
    }
}

impl Tokyo {
    async fn with(sessions: &[(&str, &str)]) -> Tokyo {
        Self::with_dir(sessions, None).await
    }

    async fn with_dir(sessions: &[(&str, &str)], subdir: Option<&str>) -> Tokyo {
        let primary = Rig::with_sessions().await;
        start_fake_sessions_in(&primary, sessions, subdir);
        let mut driver = primary.unix(vec![], false).await;
        for (tag, _) in sessions {
            driver
                .send(&ClientMsg::SessionAttach {
                    tag: (*tag).into(),
                    host: None,
                    approval_cards: false,
                })
                .await;
        }
        driver.sync().await;
        let minted = primary.mint_device("Phone");
        let mut phone = primary.device(&minted.token, &[], vec![]).await;
        phone.take_all();
        let mut tcp = primary.tcp_raw().await;
        tcp.handshake(&[], vec![], false).await;
        tcp.take_all();
        let work = primary.tmp.path().join("work");
        Tokyo {
            phone,
            tcp,
            driver,
            primary,
            work,
        }
    }

    async fn new() -> Tokyo {
        Self::with(&[("cody-1", "cody")]).await
    }

    fn tags(&self) -> SensitiveTags {
        self.primary.session_mgr.lock().unwrap().sensitive_tags()
    }

    /// `tag`'s session replays one turn carrying `canary`, and the turn ends.
    async fn play(&mut self, tag: &str, name: &str, canary: &str) {
        let line = assistant_line(json!([{"type": "text", "text": format!("says {canary}")}]));
        self.play_lines(tag, name, vec![line]).await;
    }

    /// `tag`'s session replays `lines` (one turn: the cue's own prompt, then
    /// these), and the turn ends.
    async fn play_lines(&mut self, tag: &str, name: &str, lines: Vec<Value>) {
        let path = self.work.join(format!("{name}.jsonl"));
        let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(&path, body).unwrap();
        self.driver.send(&cue(tag, &path)).await;
        self.driver
            .next_matching("the replayed turn to end", |m| {
                is_turn_completed(m) && tag_of(m) == Some(tag)
            })
            .await;
    }

    async fn attach(conn: &mut Conn, tag: &str) {
        conn.send(&ClientMsg::SessionAttach {
            tag: tag.into(),
            host: None,
            approval_cards: false,
        })
        .await;
    }

    async fn settle(&mut self) {
        tokio::time::sleep(Duration::from_millis(400)).await;
        self.phone.sync().await;
        self.tcp.sync().await;
    }
}

// ── (a) key off ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn key_off_a_marked_tokyo_session_never_reaches_the_paired_device() {
    let mut t = Tokyo::new().await;
    t.tags().mark_tag_for("cody-1", work_item_now());
    t.tags().apply_setting(false, false);
    let one = canary("OFFCANARY");
    t.play("cody-1", "one", &one).await;
    Tokyo::attach(&mut t.phone, "cody-1").await;
    t.phone.next_matching("the refusal", is_refusal).await;
    let two = canary("OFFLATER");
    t.play("cody-1", "two", &two).await;
    t.settle().await;
    assert_clean("the paired device", &t.phone, &[&one, &two]);
    assert!(t.phone.inbox.iter().all(|m| !is_snapshot(m)));
}

// ── (b) key on, work item ─────────────────────────────────────────────────────

#[tokio::test]
async fn key_on_a_work_item_session_is_read_by_the_paired_device_and_not_a_tcp_peer() {
    let mut t = Tokyo::new().await;
    t.tags().mark_tag_for("cody-1", work_item_now());
    t.tags().apply_setting(true, false);
    let one = canary("ONCANARY");
    t.play("cody-1", "one", &one).await;

    Tokyo::attach(&mut t.phone, "cody-1").await;
    t.phone.next_matching("the snapshot", is_snapshot).await;
    let two = canary("ONLATER");
    t.play("cody-1", "two", &two).await;
    t.settle().await;
    let joined = t.phone.raw.join("\n");
    assert!(joined.contains(&one), "the snapshot carries the first turn");
    assert!(joined.contains(&two), "the live frames carry the second");

    Tokyo::attach(&mut t.tcp, "cody-1").await;
    t.tcp.next_matching("the refusal", is_any_refusal).await;
    t.settle().await;
    assert_clean("the TCP peer", &t.tcp, &[&one, &two]);
}

// ── (c) key on, remote shell / held ───────────────────────────────────────────

#[tokio::test]
async fn key_on_a_remote_shell_session_is_refused_unless_the_sub_option_is_on() {
    let mut t = Tokyo::new().await;
    t.tags().mark_tag_for("cody-1", remote_shell_now());
    t.tags().apply_setting(true, false);
    let one = canary("RSCANARY");
    t.play("cody-1", "one", &one).await;
    Tokyo::attach(&mut t.phone, "cody-1").await;
    t.phone.next_matching("the refusal", is_refusal).await;
    t.settle().await;
    assert_clean("the paired device", &t.phone, &[&one]);

    // The sub-option opens it.
    t.tags().apply_setting(true, true);
    Tokyo::attach(&mut t.phone, "cody-1").await;
    t.phone.next_matching("the snapshot", is_snapshot).await;
    assert!(t.phone.raw.join("\n").contains(&one));
}

#[tokio::test]
async fn key_on_a_remote_follow_on_an_open_session_never_sends_the_device_the_next_output() {
    let mut t = Tokyo::new().await;
    t.tags().mark_tag_for("cody-1", work_item_now());
    t.tags().apply_setting(true, false);
    let one = canary("OPENCANARY");
    t.play("cody-1", "one", &one).await;
    Tokyo::attach(&mut t.phone, "cody-1").await;
    t.phone.next_matching("the snapshot", is_snapshot).await;
    t.phone.sync().await;
    t.phone.take_all();
    t.phone.raw.clear();

    let hold = t.tags().hold_sensitive("cody-1");
    let two = canary("HELDCANARY");
    t.play("cody-1", "two", &two).await;
    t.settle().await;
    assert_clean("the paired device", &t.phone, &[&two]);
    drop(hold);
}

// ── (d) built-ins ─────────────────────────────────────────────────────────────

const BUILT_INS: [(&str, &str); 7] = [
    ("fred", "fred"),
    ("teri", "teri"),
    ("huey", "huey"),
    ("huey-run", "huey"),
    ("teri-picks", "teri"),
    ("mother", "mother"),
    ("perri", "perri"),
];

/// A paired device's attach, activity and model reads of `tag` are all refused:
/// the attach with the typed refusal naming the tag it sent (`kept` as given),
/// the other two with the generic one. Never an answer with content.
async fn assert_reads_refused(t: &mut Tokyo, tag: &str, kept: Option<KeptWire>) {
    Tokyo::attach(&mut t.phone, tag).await;
    let m = t
        .phone
        .next_matching(&format!("the refusal of {tag}"), is_refusal_of(tag))
        .await;
    let (named, host, reason, got) = refusal_parts(&m);
    assert_eq!(
        (named.as_str(), host, reason),
        (tag, None, AttachRefusal::StaysOnHost),
        "{tag}"
    );
    assert_eq!(got, kept, "{tag}: what a device is told about why");
    t.phone
        .send(&ClientMsg::ActivitySnapshotRequest {
            tag: tag.into(),
            host: None,
        })
        .await;
    t.phone
        .next_matching("the refusal of the activity read", is_generic_refusal)
        .await;
    t.phone
        .send(&ClientMsg::SessionModelGet {
            tag: tag.into(),
            host: None,
        })
        .await;
    t.phone
        .next_matching("the refusal of the model read", is_generic_refusal)
        .await;
}

/// The seven built-in tags are never a paired device's to read from the
/// primary, whatever the key says.
#[tokio::test]
async fn key_on_the_built_in_agents_are_judged_exactly_as_with_the_key_off() {
    let mut t = Tokyo::with(&BUILT_INS).await;
    let canaries: Vec<String> = BUILT_INS.iter().map(|_| canary("BUILTINCANARY")).collect();
    for ((tag, _), c) in BUILT_INS.iter().zip(&canaries) {
        t.play(tag, tag, c).await;
    }
    for key_on in [false, true] {
        t.tags().apply_setting(key_on, key_on);
        for (tag, _) in BUILT_INS {
            assert_reads_refused(&mut t, tag, None).await;
        }
    }
    t.settle().await;
    let refs: Vec<&str> = canaries.iter().map(String::as_str).collect();
    assert_clean("the paired device", &t.phone, &refs);
    assert!(t.phone.inbox.iter().all(|m| !is_conversation(m)));
}

#[tokio::test]
async fn mother_and_perri_sessions_are_refused_and_their_tab_data_still_flows() {
    let mut t = Tokyo::with(&[("mother", "mother"), ("perri", "perri")]).await;
    t.tags().apply_setting(true, true);
    let cm = canary("MOTHERCANARY");
    let cp = canary("PERRICANARY");
    t.play("mother", "mother", &cm).await;
    t.play("perri", "perri", &cp).await;

    assert_reads_refused(&mut t, "mother", None).await;
    assert_reads_refused(&mut t, "perri", None).await;
    t.settle().await;
    assert_clean("the paired device", &t.phone, &[&cm, &cp]);

    // The dedicated tabs' per-focus frames are not the transcript: as ever.
    let from = |v: Value| -> ServerMsg { serde_json::from_value(v).expect("a frame") };
    t.primary.server.broadcast(from(json!({
        "type": "perri_state", "tag": "perri", "queue": [], "current": null
    })));
    t.primary.server.broadcast(from(json!({
        "type": "mother_jobs",
        "jobs": [{"id": "0123456789abcdef", "state": "running", "title": "an ordinary job"}]
    })));
    t.primary.server.broadcast(from(json!({
        "type": "approval_pending", "tag": "mother", "count": 2
    })));
    t.phone
        .next_matching(
            "Perri's state",
            |m| matches!(m, ServerMsg::PerriState { tag, .. } if tag == "perri"),
        )
        .await;
    t.phone
        .next_matching("Mother's jobs", |m| {
            matches!(m, ServerMsg::MotherJobs { .. })
        })
        .await;
    t.phone
        .next_matching(
            "Mother's approval count",
            |m| matches!(m, ServerMsg::ApprovalPending { tag, count: 2, .. } if tag == "mother"),
        )
        .await;
}

#[tokio::test]
async fn a_built_in_agent_under_a_custom_tag_is_refused() {
    let mut t = Tokyo::with(&[("ops-1", "mother"), ("ops-2", "perri")]).await;
    let c1 = canary("OPSMOTHER");
    let c2 = canary("OPSPERRI");
    t.play("ops-1", "ops1", &c1).await;
    t.play("ops-2", "ops2", &c2).await;
    for key_on in [true, false] {
        t.tags().apply_setting(key_on, key_on);
        assert_reads_refused(&mut t, "ops-1", None).await;
        assert_reads_refused(&mut t, "ops-2", None).await;
    }
    t.settle().await;
    assert_clean("the paired device", &t.phone, &[&c1, &c2]);
}

// ── (e) sending ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn key_on_a_paired_device_still_cannot_send_to_an_opened_tokyo_session() {
    let mut t = Tokyo::new().await;
    t.tags().mark_tag_for("cody-1", work_item_now());
    t.tags().apply_setting(true, false);
    let path = t.work.join("sent.jsonl");
    let said = canary("SENTCANARY");
    let line = assistant_line(json!([{"type": "text", "text": said}]));
    std::fs::write(&path, format!("{line}\n")).unwrap();
    t.phone.send(&cue("cody-1", &path)).await;
    t.phone
        .next_matching("the refusal", is_generic_refusal)
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    t.driver.sync().await;
    assert!(
        !t.driver.raw.join("\n").contains(&said),
        "the session ran the device's text"
    );
}

// ── (b) again: what a paired device is sent is redacted and capped ────────────

/// An AWS access key assembled at run time: `AKIA` and sixteen upper-case
/// alphanumerics, never the same twice.
fn aws_key() -> String {
    let u = uuid::Uuid::new_v4().simple().to_string().to_uppercase();
    format!("AKIA{}", &u[..16])
}

/// A bearer token (forty characters) assembled at run time.
fn bearer_token() -> String {
    let a = uuid::Uuid::new_v4().simple().to_string();
    let b = uuid::Uuid::new_v4().simple().to_string();
    format!("{a}{b}")[..40].to_string()
}

fn forty_kib(label: &str) -> String {
    let mut s = format!("{label}\n");
    while s.len() < 40 * 1024 {
        s.push_str("a line of ordinary tool output\n");
    }
    s
}

fn user_line(content: Value) -> Value {
    json!({
        "type": "user",
        "message": {"role": "user", "content": content},
        "parent_tool_use_id": null, "session_id": "fake-session", "uuid": uid(),
        "timestamp": STAMP,
    })
}

/// One turn's replay: prose with both secrets and 40 KiB more, a tool call
/// naming the key, and a 40 KiB tool result that starts with it.
fn secret_turn(aws: &str, bearer: &str) -> Vec<Value> {
    let tool_id = format!("toolu_{}", uid());
    vec![
        assistant_line(json!([{
            "type": "text",
            "text": format!("key {aws} and Authorization: Bearer {bearer}\n{}", forty_kib("prose")),
        }])),
        assistant_line(json!([{
            "type": "tool_use", "id": tool_id, "name": "Bash",
            "input": {"command": format!("echo {aws}")},
        }])),
        user_line(json!([{
            "type": "tool_result", "tool_use_id": tool_id, "is_error": false,
            "content": format!("{aws}\n{}", forty_kib("output")),
        }])),
    ]
}

#[tokio::test]
async fn a_tokyo_transcript_reaches_the_paired_device_redacted_and_capped() {
    let mut t = Tokyo::new().await;
    // The name is tied to this behaviour: a daemon that announces `device_read_safe_v1` to a
    // paired device must be one that does everything below.
    assert!(
        t.phone
            .features()
            .iter()
            .any(|f| f == "device_read_safe_v1"),
        "the paired device's Welcome names the capability: {:?}",
        t.phone.features()
    );
    t.tags().mark_tag_for("cody-1", work_item_now());
    t.tags().apply_setting(true, false);
    let (aws1, bearer1) = (aws_key(), bearer_token());
    t.play_lines("cody-1", "t01", secret_turn(&aws1, &bearer1))
        .await;
    for i in 2..=25 {
        t.play("cody-1", &format!("t{i:02}"), &canary("FILLER"))
            .await;
    }

    // A local peer (the operator's app, if the rig's verifier agrees, else an
    // ordinary local process: both are local) is sent everything, unchanged.
    let mut app = t.primary.unix(vec![], true).await;
    Tokyo::attach(&mut app, "cody-1").await;
    let local_snapshot = app.next_matching("the local snapshot", is_snapshot).await;
    match &local_snapshot {
        ServerMsg::SessionTurns { turns, .. } => {
            assert!(
                turns.len() >= 25,
                "a local peer is sent the whole conversation"
            );
        }
        _ => unreachable!(),
    }

    Tokyo::attach(&mut t.phone, "cody-1").await;
    let snapshot = t.phone.next_matching("the snapshot", is_snapshot).await;
    match &snapshot {
        ServerMsg::SessionTurns { turns, .. } => {
            assert!(!turns.is_empty());
            assert!(
                turns.len() <= CHAT_MAX_TURNS,
                "{} turns in the snapshot",
                turns.len()
            );
        }
        _ => unreachable!(),
    }

    // Live: a turn played after the attach carries both secrets too.
    let (aws2, bearer2) = (aws_key(), bearer_token());
    t.play_lines("cody-1", "live", secret_turn(&aws2, &bearer2))
        .await;
    t.settle().await;
    app.sync().await;

    let joined = t.phone.raw.join("\n");
    for secret in [&aws1, &bearer1, &aws2, &bearer2] {
        assert!(
            !joined.contains(secret.as_str()),
            "{secret} reached the device"
        );
    }
    assert!(joined.contains("[redacted: aws-access-key]"));
    assert!(
        joined.contains("[truncated"),
        "40 KiB of output was cut for the device"
    );
    let got = frames(&t.phone);
    assert!(
        got.iter().any(|m| matches!(
            m,
            ServerMsg::SessionTurnDelta { tag, .. } if tag == "cody-1"
        )),
        "the live turn reached the device"
    );
    for (msg, raw) in got.iter().zip(&t.phone.raw) {
        if is_conversation(msg) {
            assert!(
                is_chat_safe(msg, &marker_host(raw)),
                "a conversation frame the device was sent is not chat-safe"
            );
        }
    }

    let local = app.raw.join("\n");
    assert!(local.contains(&aws2), "a local peer is not redacted");
    assert!(local.contains(&bearer2), "a local peer is not redacted");
}

// ── (g) the typed refusal ─────────────────────────────────────────────────────

#[tokio::test]
async fn a_held_tokyo_session_is_refused_with_its_kept_reason() {
    let mut t = Tokyo::new().await;
    t.tags().mark_tag_for("cody-1", work_item_now());
    t.tags().apply_setting(false, false);
    let said = canary("HELDREASON");
    t.play("cody-1", "one", &said).await;
    let kept = Some(KeptWire {
        reason: "work_item".into(),
        shareable: false,
    });

    // By its tag.
    assert_reads_refused(&mut t, "cody-1", kept.clone()).await;

    // By the opaque id the device's focus list shows for it.
    let id = opaque_id_of(&mut t, "cody-1", "cody").await;
    assert_ne!(id, "cody-1");
    Tokyo::attach(&mut t.phone, &id).await;
    let m = t
        .phone
        .next_matching("the refusal by opaque id", is_refusal_of(&id))
        .await;
    let (named, host, reason, got) = refusal_parts(&m);
    assert_eq!(
        (named, host, reason),
        (id.clone(), None, AttachRefusal::StaysOnHost)
    );
    assert_eq!(got, kept, "the same reason by id as by tag");
    assert!(
        !serde_json::to_string(&m).unwrap().contains("cody-1"),
        "the refusal names only the id the device sent"
    );
    t.settle().await;
    assert_clean("the paired device", &t.phone, &[&said]);
}

/// A focus the device's list shows under an opaque id: the id.
async fn opaque_id_of(t: &mut Tokyo, tag: &str, agent: &str) -> String {
    t.driver
        .send(&ClientMsg::FocusRegistryPush {
            schema: None,
            focuses: vec![FocusMeta {
                initial_model: None,
                initial_effort: None,
                no_codebase: None,
                tag: tag.into(),
                display_name: "Cody".into(),
                agent_name: agent.into(),
                project_name: None,
                org: None,
                is_built_in: false,
                session_summary: None,
                label: None,
                project_path: None,
                select_for_client: None,
                cwd: None,
                keep_running: None,
                started_from: None,
            }],
        })
        .await;
    t.driver.sync().await;
    t.phone.send(&ClientMsg::FocusList { host: None }).await;
    let list = t
        .phone
        .next_matching("the focus list", |m| {
            matches!(m, ServerMsg::FocusListResp { .. })
        })
        .await;
    match list {
        ServerMsg::FocusListResp { focuses, .. } => focuses
            .iter()
            .find(|f| f.agent_name == agent && f.tag != tag && f.tag.starts_with("focus-"))
            .unwrap_or_else(|| panic!("no opaque id for {tag} in {focuses:?}"))
            .tag
            .clone(),
        _ => unreachable!(),
    }
}

// ── (i) protected repos, pane frames ──────────────────────────────────────────

/// Operator decision 2026-12-06: `phi_repos` and `share_transcripts` are the
/// satellite's settings and do not apply to a session the primary hosts itself;
/// the sharing rule alone decides. The primary has no such setting to turn on,
/// so the session simply runs in a directory named for a protected repo.
#[tokio::test]
async fn a_tokyo_session_in_a_protected_repo_is_readable_when_the_sharing_rule_opens_it() {
    let mut t = Tokyo::with_dir(&[("cody-1", "cody")], Some("admin-portal")).await;
    t.tags().mark_tag_for("cody-1", work_item_now());
    t.tags().apply_setting(true, false);
    let one = canary("PHIDIR");
    t.play("cody-1", "one", &one).await;
    Tokyo::attach(&mut t.phone, "cody-1").await;
    t.phone.next_matching("the snapshot", is_snapshot).await;
    assert!(t.phone.raw.join("\n").contains(&one));
}

#[tokio::test]
async fn a_primary_focus_pane_frame_reaches_the_paired_device_unchanged() {
    let mut t = Tokyo::new().await;
    let pane: ServerMsg = serde_json::from_value(json!({
        "type": "pane_content", "tag": "cody-1", "pane_id": "notes",
        "content": {"kind": "text", "text": "a pane's own text"},
    }))
    .unwrap();
    let before = serde_json::to_value(&pane).unwrap();
    t.primary.server.broadcast(pane);
    let got = t
        .phone
        .next_matching(
            "the pane frame",
            |m| matches!(m, ServerMsg::PaneContent { tag, .. } if tag == "cody-1"),
        )
        .await;
    assert_eq!(serde_json::to_value(&got).unwrap(), before);
}

// ── (h) held while attached ───────────────────────────────────────────────────

/// What the device must see once `become_withheld` has run: the typed refusal
/// within two seconds, and no conversation frame for the tag after it, not
/// even for a turn played afterwards.
async fn assert_ends_when_withheld(t: &mut Tokyo, expected_reason: Option<&str>) -> ServerMsg {
    let ended = tokio::time::timeout(
        Duration::from_secs(2),
        t.phone
            .next_matching("the refusal", is_refusal_of("cody-1")),
    )
    .await
    .expect("the device was told within 2 s");
    let (_, host, reason, kept) = refusal_parts(&ended);
    assert_eq!((host, reason), (None, AttachRefusal::StaysOnHost));
    let kept = kept.expect("a held session says why");
    assert!(!kept.shareable, "the primary has no Share");
    if let Some(want) = expected_reason {
        assert_eq!(kept.reason, want);
    }

    t.phone.sync().await;
    t.phone.take_all();
    t.phone.raw.clear();
    let later = canary("AFTERREFUSAL");
    t.play("cody-1", "after", &later).await;
    t.settle().await;
    assert_clean("the paired device", &t.phone, &[&later]);
    let after: Vec<ServerMsg> = frames(&t.phone);
    assert!(
        after
            .iter()
            .all(|m| !(is_conversation(m) && conversation_tag(m) == Some("cody-1"))),
        "a conversation frame followed the refusal: {after:?}"
    );
    ended
}

#[tokio::test]
async fn a_tokyo_session_held_mid_attach_ends_within_2_s() {
    let mut t = Tokyo::new().await;
    t.tags().mark_tag_for("cody-1", work_item_now());
    t.tags().apply_setting(true, false);
    let one = canary("MIDATTACH");
    t.play("cody-1", "one", &one).await;
    Tokyo::attach(&mut t.phone, "cody-1").await;
    t.phone.next_matching("the snapshot", is_snapshot).await;
    t.phone.sync().await;

    let hold = t.tags().hold_sensitive("cody-1");
    assert_ends_when_withheld(&mut t, None).await;

    // The read was ended, not paused: once the session opens again nothing of
    // it reaches the device until the device attaches again.
    drop(hold);
    t.phone.raw.clear();
    t.phone.take_all();
    let reopened = canary("REOPENED");
    t.play("cody-1", "reopened", &reopened).await;
    t.settle().await;
    assert_clean("the detached device", &t.phone, &[&reopened]);
    assert!(
        frames(&t.phone)
            .iter()
            .all(|m| !(is_conversation(m) && conversation_tag(m) == Some("cody-1"))),
        "a conversation frame reached a device whose read was ended"
    );
}

#[tokio::test]
async fn a_tokyo_session_whose_key_goes_off_mid_attach_ends_within_2_s_for_its_reason() {
    let mut t = Tokyo::new().await;
    t.tags().mark_tag_for("cody-1", work_item_now());
    t.tags().apply_setting(true, false);
    let one = canary("KEYOFF");
    t.play("cody-1", "one", &one).await;
    Tokyo::attach(&mut t.phone, "cody-1").await;
    t.phone.next_matching("the snapshot", is_snapshot).await;
    t.phone.sync().await;

    t.tags().apply_setting(false, false);
    assert_ends_when_withheld(&mut t, Some("work_item")).await;
}
