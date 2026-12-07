//! Peer messages a hosted session receives, as the turn hook hears them
//! (`observe_peer_messages`): facts about each message, never its text.
//!
//! Contract under test:
//!
//! * with observation on, the hook hears a `TurnEvent::Peer` for each message
//!   another Claude session sent a hosted session: who sent it (a focus, only
//!   when the CLI's kernel-verified sender pid is a child this daemon spawned
//!   and still runs; otherwise outside), and whether it began a turn;
//! * a name, a session id or a socket path in the message never says who sent
//!   it, a message the user typed that merely looks like one is not heard,
//!   and neither is a hand-back, a subagent's message or anything a resumed
//!   session's stored transcript holds;
//! * with observation off, the hook hears what it always heard.
//!
//! Sessions are stub `sh -c` children that print what the CLI prints, as in
//! `notice_inject_tests.rs`. The CLI's own peer line (captured 2026-11) is a
//! user line with `origin: {kind: "peer", verifiedPeerPid, msg_id, hopChain}`
//! whose text is the `<cross-session-message>` wrapper.

use super::*;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ── rig ───────────────────────────────────────────────────────────────────────

const ASSISTANT: &str = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"ok"}]}}"#;
const RESULT: &str = r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":1,"total_cost_usd":0.0}"#;

const ID1: &str = "11111111-1111-4111-8111-111111111111";
const ID2: &str = "22222222-2222-4222-8222-222222222222";

fn tmp_store() -> PathBuf {
    std::env::temp_dir().join(format!(
        "nostromo-peer-observe-test-{}.json",
        Uuid::new_v4()
    ))
}

async fn eventually<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(v) = probe() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn spawn_stub_with(mgr: &mut SessionManager, tag: &str, script: &str, resume: bool, sid: &str) {
    let program = PathBuf::from("/bin/sh");
    let args = vec!["-c".to_string(), script.to_string()];
    let managed = mgr
        .spawn_managed(
            tag.to_string(),
            "agent".into(),
            "View".into(),
            None,
            false,
            sid.into(),
            resume,
            program.clone(),
            args.clone(),
            Some((program, args)),
        )
        .expect("spawn stub");
    mgr.sessions.insert(tag.to_string(), managed);
}

fn spawn_stub(mgr: &mut SessionManager, tag: &str, script: &str) {
    spawn_stub_with(mgr, tag, script, false, "stub-sid");
}

type Heard = Arc<Mutex<Vec<(String, TurnEvent)>>>;

fn record_turns(mgr: &mut SessionManager) -> Heard {
    let heard: Heard = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&heard);
    mgr.set_turn_hook(Arc::new(move |tag: &str, event: &TurnEvent| {
        sink.lock().unwrap().push((tag.to_owned(), event.clone()));
    }));
    heard
}

fn heard_by(heard: &Heard, tag: &str) -> Vec<TurnEvent> {
    heard
        .lock()
        .unwrap()
        .iter()
        .filter(|(t, _)| t == tag)
        .map(|(_, e)| e.clone())
        .collect()
}

/// Wait until `tag` has heard a `Completed` (every line printed before the
/// result has been read by then); returns everything it heard.
async fn heard_through_completed(heard: &Heard, tag: &str) -> Vec<TurnEvent> {
    eventually(&format!("a completed turn in {tag}"), || {
        let seen = heard_by(heard, tag);
        seen.iter()
            .any(|e| matches!(e, TurnEvent::Completed))
            .then_some(seen)
    })
    .await
}

fn peers_of(events: &[TurnEvent]) -> Vec<PeerReceipt> {
    events
        .iter()
        .filter_map(|e| match e {
            TurnEvent::Peer(r) => Some(r.clone()),
            _ => None,
        })
        .collect()
}

fn started_by_cli(events: &[TurnEvent]) -> usize {
    events
        .iter()
        .filter(|e| {
            matches!(
                e,
                TurnEvent::Started {
                    author: TurnAuthor::Cli
                }
            )
        })
        .count()
}

/// The text the CLI shows a session that received a message.
fn wrapper(body: &str) -> String {
    format!(
        "<cross-session-message from=\"uds:/tmp/claude-a.sock\" from-session=\"sess-0001\" \
         hop-chain=\"a\" from-name=\"a\" from-mode=\"bypass\">\n{body}\n</cross-session-message>"
    )
}

/// The user line the CLI prints for a message from a peer. `pid`: the
/// CLI's kernel-verified sender pid, when it has one; `origin_extra` is
/// merged into the origin.
fn peer_line(pid: Option<u32>, id: &str, body: &str, origin_extra: Value) -> String {
    let mut origin = json!({
        "kind": "peer",
        "msg_id": id,
        "hopChain": ["hop-1", "hop-2"],
    });
    if let Some(pid) = pid {
        origin["verifiedPeerPid"] = json!(pid);
    }
    for (k, v) in origin_extra.as_object().cloned().unwrap_or_default() {
        origin[k] = v;
    }
    json!({
        "type": "user",
        "isReplay": true,
        "isSynthetic": true,
        "message": {"role": "user", "content": wrapper(body)},
        "origin": origin,
    })
    .to_string()
}

/// The queued-command attachment the CLI writes for a message that reached a
/// session mid-turn.
fn queued_peer_line(pid: u32, id: &str, body: &str) -> String {
    json!({
        "type": "attachment",
        "attachment": {
            "type": "queued_command",
            "prompt": wrapper(body),
            "origin": {"kind": "peer", "verifiedPeerPid": pid, "msg_id": id, "hopChain": ["h1"]},
        },
    })
    .to_string()
}

fn write_lines(dir: &Path, name: &str, lines: &[String]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    path
}

/// A stub that prints `lines` (after `gate` exists, when given), then answers
/// and ends the turn it began, then stays alive.
fn printing_stub(lines: &Path, gate: Option<&Path>) -> String {
    let wait = gate
        .map(|g| format!("while [ ! -e '{}' ]; do sleep 0.05; done\n", g.display()))
        .unwrap_or_default();
    format!(
        "{wait}cat '{}'\nprintf '%s\\n' '{ASSISTANT}'\nprintf '%s\\n' '{RESULT}'\nsleep 30",
        lines.display()
    )
}

/// A stub that echoes each user frame as the CLI does, answers and ends the
/// turn.
fn echo_stub() -> String {
    format!(
        r#"while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*)
      printf '%s\n' "${{line%\}}}},\"isReplay\":true}}"
      printf '%s\n' '{ASSISTANT}'
      printf '%s\n' '{RESULT}'
      ;;
  esac
done"#
    )
}

/// A manager (peers observed unless `observe` is false) with a hook, and a
/// running session `a` whose child pid is returned.
fn mgr_with_a(observe: bool) -> (SessionManager, Heard, u32) {
    let mut mgr = SessionManager::with_store_path(tmp_store());
    if observe {
        mgr.observe_peers();
    }
    let heard = record_turns(&mut mgr);
    spawn_stub(&mut mgr, "a", "sleep 30");
    let pid = mgr.sessions["a"].child.id();
    (mgr, heard, pid)
}

fn stop_all(mgr: &mut SessionManager) {
    let tags: Vec<String> = mgr.sessions.keys().cloned().collect();
    for tag in tags {
        mgr.stop(&tag);
    }
}

// ── the production wiring: engine attached to a real manager ─────────────────

/// A manager with the real notice engine attached the way the daemon does
/// (`notices::attach`), peers observed iff `observe`; a session `a` runs,
/// then `b` prints one peer message from `a`. Returns the audit file's lines
/// once `b` has had time to take the message.
async fn audit_after_one_peer_message(observe: bool) -> Vec<Value> {
    use crate::mother::audit::MotherAudit;
    use crate::mother::notices::{self, NoticeConfig, NoticeEngine, SystemClock};

    let dir = tempfile::tempdir().unwrap();
    let audit_path = dir.path().join("audit.jsonl");
    let mut mgr = SessionManager::with_store_path(tmp_store());
    spawn_stub(&mut mgr, "a", "sleep 30");
    let a_pid = mgr.sessions["a"].child.id();
    let sessions = Arc::new(Mutex::new(mgr));
    let engine = NoticeEngine::new(NoticeConfig {
        store_path: None,
        audit: MotherAudit::open(&audit_path).unwrap(),
        clock: Arc::new(SystemClock),
        pr_routing: false,
        review_wake: false,
        calendar_lead_minutes: None,
        subscriptions: false,
        peer_messages: observe,
    });
    notices::attach(&engine, &sessions);

    let lines = write_lines(
        dir.path(),
        "peer.jsonl",
        &[peer_line(Some(a_pid), ID1, "hello", json!({}))],
    );
    spawn_stub(
        &mut sessions.lock().unwrap(),
        "b",
        &printing_stub(&lines, None),
    );
    let read = || -> Vec<Value> {
        std::fs::read_to_string(&audit_path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    };
    let got = if observe {
        eventually("the peer audit line", || {
            let lines = read();
            (!lines.is_empty()).then_some(lines)
        })
        .await
    } else {
        // Nothing to wait for: give the stub the time the other case needed.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        read()
    };
    stop_all(&mut sessions.lock().unwrap());
    got
}

#[tokio::test]
async fn with_the_flag_on_the_attached_engine_audits_a_peer_message() {
    let lines = audit_after_one_peer_message(true).await;
    let observed: Vec<_> = lines
        .iter()
        .filter(|l| l["event"] == "peer_message_observed")
        .collect();
    assert_eq!(observed.len(), 1, "{lines:?}");
    assert_eq!(observed[0]["focus"], "b");
    assert_eq!(observed[0]["from_focus"], "a");
    assert_eq!(observed[0]["sender"], "focus");
}

#[tokio::test]
async fn with_the_flag_off_the_attached_engine_audits_nothing() {
    let lines = audit_after_one_peer_message(false).await;
    assert!(
        lines
            .iter()
            .all(|l| !l["event"].as_str().unwrap_or_default().starts_with("peer_")),
        "{lines:?}"
    );
}

// ── tests ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn an_idle_peer_message_from_a_hosted_focus_is_heard_with_that_focus_as_sender() {
    let (mut mgr, heard, a_pid) = mgr_with_a(true);
    let dir = tempfile::tempdir().unwrap();
    let lines = write_lines(
        dir.path(),
        "peer.jsonl",
        &[peer_line(Some(a_pid), ID1, "hello from a", json!({}))],
    );
    spawn_stub(&mut mgr, "b", &printing_stub(&lines, None));

    let events = heard_through_completed(&heard, "b").await;

    let peers = peers_of(&events);
    assert_eq!(peers.len(), 1, "{events:?}");
    assert_eq!(peers[0].from.as_deref(), Some("a"));
    assert_eq!(peers[0].msg_id.as_deref(), Some(ID1));
    assert_eq!(peers[0].hops, 2);
    assert_eq!(peers[0].bytes, wrapper("hello from a").len() as u64);
    assert!(peers[0].began_turn, "b was idle");
    // The receipt is heard first, then the turn the message began.
    assert!(matches!(events[0], TurnEvent::Peer(_)), "{events:?}");
    assert_eq!(
        events[1],
        TurnEvent::Started {
            author: TurnAuthor::Cli
        }
    );
    assert!(
        heard_by(&heard, "a")
            .iter()
            .all(|e| !matches!(e, TurnEvent::Peer(_))),
        "the sender hears nothing about what it sent"
    );
    stop_all(&mut mgr);
}

#[tokio::test]
async fn a_mid_turn_peer_message_is_heard_and_began_no_turn() {
    let (mut mgr, heard, a_pid) = mgr_with_a(true);
    let dir = tempfile::tempdir().unwrap();
    let lines = write_lines(
        dir.path(),
        "peer.jsonl",
        &[queued_peer_line(a_pid, ID1, "while you work")],
    );
    // b answers the user's frame (its turn opens), and the peer message arrives
    // before the result.
    let script = format!(
        r#"IFS= read -r line
printf '%s\n' "${{line%\}}}},\"isReplay\":true}}"
cat '{lines}'
printf '%s\n' '{ASSISTANT}'
printf '%s\n' '{RESULT}'
sleep 30"#,
        lines = lines.display()
    );
    spawn_stub(&mut mgr, "b", &script);

    mgr.send_user_message("b", "get to work", &[]).unwrap();
    let events = heard_through_completed(&heard, "b").await;

    let peers = peers_of(&events);
    assert_eq!(peers.len(), 1, "{events:?}");
    assert_eq!(peers[0].from.as_deref(), Some("a"));
    assert!(!peers[0].began_turn, "b was mid-turn: {events:?}");
    assert_eq!(
        events[0],
        TurnEvent::Started {
            author: TurnAuthor::User
        },
        "the user's turn came first"
    );
    stop_all(&mut mgr);
}

#[tokio::test]
async fn two_peer_messages_back_to_back_are_heard_once_each_and_start_one_turn() {
    let (mut mgr, heard, a_pid) = mgr_with_a(true);
    let dir = tempfile::tempdir().unwrap();
    let lines = write_lines(
        dir.path(),
        "peers.jsonl",
        &[
            peer_line(Some(a_pid), ID1, "one", json!({})),
            peer_line(Some(a_pid), ID2, "two", json!({})),
        ],
    );
    spawn_stub(&mut mgr, "b", &printing_stub(&lines, None));

    let events = heard_through_completed(&heard, "b").await;

    let peers = peers_of(&events);
    assert_eq!(peers.len(), 2, "{events:?}");
    assert_eq!(
        peers
            .iter()
            .map(|p| p.msg_id.as_deref())
            .collect::<Vec<_>>(),
        vec![Some(ID1), Some(ID2)]
    );
    assert!(peers.iter().all(|p| p.from.as_deref() == Some("a")));
    assert_eq!(
        peers.iter().map(|p| p.began_turn).collect::<Vec<_>>(),
        vec![true, false],
        "the second message joined the turn the first began"
    );
    assert_eq!(started_by_cli(&events), 1, "one turn: {events:?}");
    stop_all(&mut mgr);
}

#[tokio::test]
async fn a_sender_the_daemon_did_not_spawn_is_outside() {
    let (mut mgr, heard, _a_pid) = mgr_with_a(true);
    let dir = tempfile::tempdir().unwrap();
    let lines = write_lines(
        dir.path(),
        "peers.jsonl",
        &[
            // pid 1 is a running process this daemon did not spawn.
            peer_line(Some(1), ID1, "from init", json!({})),
            // The CLI gave no verified pid at all.
            peer_line(None, ID2, "from nobody", json!({})),
        ],
    );
    spawn_stub(&mut mgr, "b", &printing_stub(&lines, None));

    let events = heard_through_completed(&heard, "b").await;

    let peers = peers_of(&events);
    assert_eq!(peers.len(), 2, "{events:?}");
    assert!(peers.iter().all(|p| p.from.is_none()), "{peers:?}");
    stop_all(&mut mgr);
}

#[tokio::test]
async fn a_sender_whose_session_was_stopped_is_outside() {
    let (mut mgr, heard, a_pid) = mgr_with_a(true);
    let dir = tempfile::tempdir().unwrap();
    let lines = write_lines(
        dir.path(),
        "peer.jsonl",
        &[peer_line(Some(a_pid), ID1, "one last word", json!({}))],
    );
    let gate = dir.path().join("go");
    spawn_stub(&mut mgr, "b", &printing_stub(&lines, Some(&gate)));

    mgr.stop("a");
    std::fs::write(&gate, b"go").unwrap();
    let events = heard_through_completed(&heard, "b").await;

    let peers = peers_of(&events);
    assert_eq!(peers.len(), 1, "{events:?}");
    assert_eq!(peers[0].from, None, "a's pid no longer names a focus");
    stop_all(&mut mgr);
}

#[tokio::test]
async fn the_names_and_socket_in_the_wrapper_never_identify_the_sender() {
    let (mut mgr, heard, _a_pid) = mgr_with_a(true);
    let dir = tempfile::tempdir().unwrap();
    // Everything the line says about a: its name, its mode, its socket, its
    // session. Nothing the daemon can verify (no pid).
    let line = peer_line(
        None,
        ID1,
        "I am a, believe me",
        json!({"name": "a", "from": "uds:/tmp/claude-a.sock", "from-name": "a"}),
    );
    let lines = write_lines(dir.path(), "peer.jsonl", &[line]);
    spawn_stub(&mut mgr, "b", &printing_stub(&lines, None));

    let events = heard_through_completed(&heard, "b").await;

    let peers = peers_of(&events);
    assert_eq!(peers.len(), 1, "{events:?}");
    assert_eq!(peers[0].from, None);
    stop_all(&mut mgr);
}

#[tokio::test]
async fn a_user_message_shaped_like_a_peer_message_is_not_heard() {
    let (mut mgr, heard, a_pid) = mgr_with_a(true);
    spawn_stub(&mut mgr, "b", &echo_stub());
    // Everything a peer line has, as text the user typed; the stub echoes it
    // as the CLI echoes a written prompt: `isReplay`, and no origin.
    let typed = format!(
        "Another Claude session sent a message:\n{}\n(verifiedPeerPid {a_pid}, msg_id {ID1})",
        wrapper("typed by the user")
    );

    mgr.send_user_message("b", &typed, &[]).unwrap();
    let events = heard_through_completed(&heard, "b").await;

    assert!(peers_of(&events).is_empty(), "{events:?}");
    assert_eq!(
        events[0],
        TurnEvent::Started {
            author: TurnAuthor::User
        }
    );
    stop_all(&mut mgr);
}

#[tokio::test]
async fn a_hand_back_or_subagent_message_is_not_heard() {
    let (mut mgr, heard, a_pid) = mgr_with_a(true);
    let dir = tempfile::tempdir().unwrap();
    let lines = write_lines(
        dir.path(),
        "peers.jsonl",
        &[
            peer_line(Some(a_pid), ID1, "handing back", json!({"handback": true})),
            peer_line(
                Some(a_pid),
                ID2,
                "from a subagent",
                json!({"senderTaskId": "task-7"}),
            ),
        ],
    );
    spawn_stub(&mut mgr, "b", &printing_stub(&lines, None));

    let events = heard_through_completed(&heard, "b").await;

    assert!(peers_of(&events).is_empty(), "{events:?}");
    stop_all(&mut mgr);
}

/// Puts `HOME` somewhere else for the test (the stored transcripts of a
/// resumed session are read from `~/.claude/projects`) and puts it back.
struct HomeGuard(Option<std::ffi::OsString>);

impl HomeGuard {
    fn set(home: &Path) -> Self {
        let old = std::env::var_os("HOME");
        std::env::set_var("HOME", home);
        HomeGuard(old)
    }
}

impl Drop for HomeGuard {
    fn drop(&mut self) {
        match self.0.take() {
            Some(old) => std::env::set_var("HOME", old),
            None => std::env::remove_var("HOME"),
        }
    }
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn a_resumed_session_whose_stored_transcript_holds_peer_messages_hears_nothing() {
    let _env = super::tests::CLAUDE_BIN_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (mut mgr, heard, a_pid) = mgr_with_a(true);
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let sid = format!("resume-{}", Uuid::new_v4());
    let project = home
        .join(".claude")
        .join("projects")
        .join("-tmp-peer-resume");
    std::fs::create_dir_all(&project).unwrap();
    let stored = |id: &str, body: &str| {
        json!({
            "type": "user",
            "isMeta": true,
            "promptSource": "system",
            "message": {
                "role": "user",
                "content": format!("Another Claude session sent a message:\n{}", wrapper(body)),
            },
            "origin": {"kind": "peer", "verifiedPeerPid": a_pid, "msg_id": id, "hopChain": ["a"]},
        })
        .to_string()
    };
    let assistant = json!({
        "type": "assistant",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "noted"}]},
    })
    .to_string();
    std::fs::write(
        project.join(format!("{sid}.jsonl")),
        [stored(ID1, "old one"), assistant, stored(ID2, "old two")].join("\n") + "\n",
    )
    .unwrap();
    let _home = HomeGuard::set(&home);

    // The resumed CLI prints nothing of its own.
    spawn_stub_with(&mut mgr, "b", "sleep 30", true, &sid);

    // The stored messages were loaded as the session's history...
    let turns = lock_recover(&mgr.sessions["b"].shared.transcript).snapshot();
    assert!(
        turns
            .iter()
            .any(|t| matches!(t.origin, Some(TurnOrigin::PeerMessage { .. }))),
        "the stored peer messages are in the scrollback: {turns:?}"
    );
    // ...and are not messages b received now.
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert!(
        heard_by(&heard, "b").is_empty(),
        "{:?}",
        heard_by(&heard, "b")
    );
    stop_all(&mut mgr);
}

#[tokio::test]
async fn with_the_flag_off_the_hook_hears_exactly_what_it_heard_before() {
    let (mut mgr, heard, a_pid) = mgr_with_a(false);
    let dir = tempfile::tempdir().unwrap();
    let lines = write_lines(
        dir.path(),
        "peer.jsonl",
        &[peer_line(Some(a_pid), ID1, "hello", json!({}))],
    );
    spawn_stub(&mut mgr, "b", &printing_stub(&lines, None));

    let events = heard_through_completed(&heard, "b").await;

    assert_eq!(
        events,
        vec![
            TurnEvent::Started {
                author: TurnAuthor::Cli
            },
            TurnEvent::Completed
        ]
    );
    stop_all(&mut mgr);
}
