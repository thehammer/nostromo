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
//! * (b) key on, work-item mark: the paired device attaches and reads it; a TCP
//!   peer on the same primary is still refused and never reads it;
//! * (c) key on, remote-shell mark or a held session: refused, no canary, and a
//!   remote follow on an open session cuts the device off;
//! * (d) key on: the built-in agents' tags are still refused;
//! * (e) key on: `SessionSend` from the paired device is still refused (Tokyo
//!   offers a device no way to write to its own sessions).
//!
//! (f), that the primary's ingest of a satellite's frames still uses the raw
//! registry, is a unit test in `src/ipc/router.rs`.

#![recursion_limit = "512"]
#![allow(clippy::type_complexity, clippy::result_large_err, dead_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::Utc;
use nostromo::ipc::device_sharing::{MarkCode, MarkReason};
use nostromo::ipc::peer::SensitiveTags;
use nostromo::ipc::protocol::{ClientMsg, ServerMsg};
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

fn is_refusal(m: &ServerMsg) -> bool {
    match m {
        ServerMsg::SessionAttachRefused { .. } => true,
        ServerMsg::Error { message } => message.starts_with("requires_secure_connection"),
        _ => false,
    }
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
    for (tag, agent) in sessions {
        primary
            .session_mgr
            .lock()
            .unwrap()
            .spawn_session(
                (*tag).into(),
                (*agent).into(),
                "View".into(),
                Some(work.clone()),
                None,
                false,
            )
            .expect("the session starts");
    }
}

impl Tokyo {
    async fn with(sessions: &[(&str, &str)]) -> Tokyo {
        let primary = Rig::with_sessions().await;
        start_fake_sessions(&primary, sessions);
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
        let path = self.work.join(format!("{name}.jsonl"));
        let line = assistant_line(json!([{"type": "text", "text": format!("says {canary}")}]));
        std::fs::write(&path, format!("{line}\n")).unwrap();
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
    t.tcp.next_matching("the refusal", is_refusal).await;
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

/// What a built-in tag shows a paired device is the key's business not at all:
/// the raw registry decides it, key on or off. Teri, Fred and Huey's sessions
/// are refused; the tags the raw registry never called sensitive (Mother's and
/// Perri's, which have dedicated tabs) are answered exactly as before.
#[tokio::test]
async fn key_on_the_built_in_agents_are_judged_exactly_as_with_the_key_off() {
    let built_ins = [
        ("fred", "fred"),
        ("teri", "teri"),
        ("huey", "huey"),
        ("mother", "mother"),
        ("perri", "perri"),
        ("teri-picks", "teri"),
        ("huey-run", "huey"),
    ];
    let mut t = Tokyo::with(&built_ins).await;
    let canaries: Vec<String> = built_ins.iter().map(|_| canary("BUILTINCANARY")).collect();
    for ((tag, _), c) in built_ins.iter().zip(&canaries) {
        t.play(tag, tag, c).await;
    }
    let outcome = |t: &mut Tokyo, key_on: bool| {
        t.tags().apply_setting(key_on, key_on);
        t.phone.raw.clear();
        t.phone.take_all();
    };
    let mut off = Vec::new();
    let mut on = Vec::new();
    for key_on in [false, true] {
        outcome(&mut t, key_on);
        for ((tag, _), c) in built_ins.iter().zip(&canaries) {
            t.phone.raw.clear();
            t.phone.take_all();
            Tokyo::attach(&mut t.phone, tag).await;
            t.settle().await;
            let got = t.phone.raw.join("\n").contains(c);
            t.phone
                .send(&ClientMsg::SessionDetach {
                    tag: (*tag).into(),
                    host: None,
                })
                .await;
            t.phone.sync().await;
            if key_on { &mut on } else { &mut off }.push((*tag, got));
        }
    }
    assert_eq!(
        on, off,
        "the key changed what a built-in tag shows a device"
    );
    for (tag, got) in &on {
        if ["fred", "teri", "huey"].contains(tag) {
            assert!(!got, "{tag}: a canary reached the paired device");
        }
    }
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
    t.phone.next_matching("the refusal", is_refusal).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    t.driver.sync().await;
    assert!(
        !t.driver.raw.join("\n").contains(&said),
        "the session ran the device's text"
    );
}
