//! The offer binding with real sessions (`docs/terminal.md`, "Offered
//! commands", "The binding").
//!
//! Each focus runs a stub session (`/bin/sh -c 'printf …'`) whose stdout the
//! daemon reads exactly as it reads `claude --output-format stream-json`. The
//! MCP half is the registry's `offer` (what `nostromo.offer_command` calls with
//! the caller's self-declared tag). The registry's clock is the test's.
//!
//! * O2-1: an offer binds with its own focus's stdout, in either order.
//! * O2-2: a session in focus A that claims F's tag makes nothing runnable in
//!   F; A's own call becomes `not_runnable_here`, and the mismatch is audited.
//! * O2-3: a replayed (`isReplay`) line and the transcript loaded from a
//!   session file (`load_scrollback`, on resume) never count as a call.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use nostromo::ipc::protocol::{CommandOfferWire, OfferState, RunGesture};
use nostromo::ipc::SessionManager;
use nostromo::terminal::audit::AuditLog;
use nostromo::terminal::offers::{OfferArgs, OfferOperators, OfferRegistry};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

#[path = "support/run_rig.rs"]
mod rig;

const F: &str = "bind-f";
const A: &str = "bind-a";
const TOOL_NAME: &str = "mcp__nostromo__nostromo_offer_command";

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `HOME` is a scratch directory (so `~/.claude/projects` is the test's), and
/// `claude` is a stub that reads its stdin and prints nothing.
fn process_env() -> PathBuf {
    static ONCE: Once = Once::new();
    let home = rig::isolate_process_env();
    ONCE.call_once(|| {
        let stub = home.join("stub-claude");
        std::fs::write(&stub, "#!/bin/sh\ncat > /dev/null\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::env::set_var("NOSTROMO_CLAUDE_BIN", &stub);
    });
    home
}

struct Bind {
    tmp: TempDir,
    audit_path: PathBuf,
    reg: Arc<OfferRegistry>,
    clock: Arc<Mutex<DateTime<Utc>>>,
    mgr: SessionManager,
}

impl Drop for Bind {
    fn drop(&mut self) {
        self.mgr.kill_all_on_shutdown();
    }
}

impl Bind {
    fn new() -> Self {
        process_env();
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let audit_path = root.join("audit").join("terminal.jsonl");
        let reg = OfferRegistry::new(AuditLog::open(&audit_path).unwrap());
        let clock = Arc::new(Mutex::new(Utc::now()));
        let c = Arc::clone(&clock);
        reg.set_clock(move || *c.lock().unwrap());
        reg.set_operators(OfferOperators::On);
        let mut mgr = SessionManager::with_store_path(root.join("sessions.json"));
        mgr.configure_offers(Arc::clone(&reg));
        Self {
            tmp,
            audit_path,
            reg,
            clock,
            mgr,
        }
    }

    fn now(&self) -> DateTime<Utc> {
        *self.clock.lock().unwrap()
    }

    fn advance_s(&self, s: i64) {
        *self.clock.lock().unwrap() += chrono::Duration::seconds(s);
    }

    /// The MCP half: a call claiming `tag`.
    fn offer(&self, tag: &str, command: &str) -> String {
        self.reg
            .offer(
                tag,
                Some("cody"),
                OfferArgs {
                    command: command.into(),
                    note: None,
                    replaces: None,
                },
                self.now(),
            )
            .unwrap_or_else(|r| panic!("refused: {r:?}"))
            .offer_id
    }

    /// A stub session for `tag` that prints `lines`, then a turn with `marker`
    /// in it, and stays alive.
    fn spawn(&mut self, tag: &str, lines: &[String], marker: &str) {
        let mut all: Vec<String> = vec![json!({
            "type": "user",
            "message": { "role": "user", "content": "go" },
            "isReplay": true,
        })
        .to_string()];
        all.extend(lines.iter().cloned());
        all.push(
            json!({
                "type": "assistant",
                "message": { "role": "assistant", "content": [{ "type": "text", "text": marker }] },
            })
            .to_string(),
        );
        all.push(
            json!({
                "type": "result", "subtype": "success", "is_error": false,
                "duration_ms": 5, "total_cost_usd": 0.0,
            })
            .to_string(),
        );
        for l in &all {
            assert!(!l.contains('\''), "harness: no single quote in a stub line");
        }
        let quoted: Vec<String> = all.iter().map(|l| format!("'{l}'")).collect();
        // `cat` (not `exec cat > …`, which would close the stdout pipe) keeps the
        // session alive until the daemon closes its stdin.
        let script = format!("printf '%s\\n' {}; cat > /dev/null", quoted.join(" "));
        self.mgr
            .spawn_program_for_test(tag, "/bin/sh".into(), vec!["-c".into(), script])
            .expect("spawn the stub session");
    }

    fn transcript_text(&self, tag: &str) -> String {
        self.mgr
            .recent_turns_of(tag, 20)
            .map(|t| serde_json::to_string(&t).unwrap())
            .unwrap_or_default()
    }

    /// Wait until `tag`'s reader has read the line holding `marker` (and so
    /// every line before it).
    async fn read_through(&self, tag: &str, marker: &str) {
        let deadline = Instant::now() + rig::WAIT;
        while !self.transcript_text(tag).contains(marker) {
            assert!(
                Instant::now() < deadline,
                "the reader of {tag} never read {marker}; transcript: {}",
                self.transcript_text(tag)
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// `Some(())` once `cond` holds; `None` if it never did within the wait.
    async fn wait_until(&self, what: &str, cond: impl Fn(&Self) -> bool) -> Option<()> {
        let deadline = Instant::now() + rig::WAIT;
        while !cond(self) {
            if Instant::now() >= deadline {
                eprintln!("timed out waiting for {what}");
                return None;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Some(())
    }

    fn list(&self, tag: &str) -> Vec<CommandOfferWire> {
        self.reg.offers_for(tag)
    }

    fn live(&self, tag: &str) -> Vec<CommandOfferWire> {
        self.list(tag)
            .into_iter()
            .filter(|o| o.state == OfferState::Live)
            .collect()
    }

    fn events(&self, name: &str) -> Vec<Value> {
        std::fs::read_to_string(&self.audit_path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|l| l["event"] == name)
            .collect()
    }

    fn scratch(&self) -> &Path {
        self.tmp.path()
    }
}

/// An assistant line in which the model calls the offer tool.
fn call_line(tool_use_id: &str, command: &str, replay: bool) -> String {
    let mut v = json!({
        "type": "assistant",
        "message": {
            "role": "assistant",
            "content": [
                { "type": "tool_use", "id": tool_use_id, "name": TOOL_NAME, "input": { "command": command } }
            ],
        },
    });
    if replay {
        v["isReplay"] = json!(true);
    }
    v.to_string()
}

// ── O2-1: either order ───────────────────────────────────────────────────────

#[tokio::test]
async fn o2_1_a_call_seen_on_the_focus_stdout_first_binds_the_offer_that_follows() {
    let mut b = Bind::new();
    b.spawn(F, &[call_line("toolu_f1", "ls -la", false)], "MARK-F1");
    b.read_through(F, "MARK-F1").await;
    assert!(
        b.list(F).is_empty(),
        "no card before the offer call: {:?}",
        b.list(F)
    );
    let id = b.offer(F, "ls -la");
    let live = b.live(F);
    assert_eq!(live.len(), 1, "{:?}", b.list(F));
    assert_eq!(live[0].offer_id, id);
    assert_eq!(live[0].tool_use_id, "toolu_f1");
    assert_eq!(live[0].command, "ls -la");
}

#[tokio::test]
async fn o2_1_an_offer_made_first_binds_when_the_focus_stdout_shows_the_call() {
    let mut b = Bind::new();
    let id = b.offer(F, "git status");
    assert!(b.list(F).is_empty(), "a pending offer is not shown");
    b.spawn(F, &[call_line("toolu_f1", "git status", false)], "MARK-F2");
    b.wait_until("the offer to go live", |b| !b.live(F).is_empty())
        .await
        .unwrap_or_else(|| {
            panic!(
                "never live: {:?}; audit: {:?}",
                b.list(F),
                b.events("offer_unbound")
            )
        });
    let live = b.live(F);
    assert_eq!(live[0].offer_id, id);
    assert_eq!(live[0].tool_use_id, "toolu_f1");
    b.advance_s(2);
    assert!(b
        .reg
        .check_run(
            F,
            &id,
            &sha256_hex("git status"),
            RunGesture::CmdRun,
            b.now()
        )
        .is_ok());
    let bound = b.events("offer_bound");
    assert_eq!(bound.len(), 1);
    assert_eq!(bound[0]["tool_use_id"], "toolu_f1");
}

#[tokio::test]
async fn o2_1_the_session_ending_expires_its_offers() {
    let mut b = Bind::new();
    let id = b.offer(F, "uptime");
    // This stub exits after printing.
    let line = call_line("toolu_f1", "uptime", false);
    b.mgr
        .spawn_program_for_test(
            F,
            "/bin/sh".into(),
            vec!["-c".into(), format!("printf '%s\\n' '{line}'")],
        )
        .expect("spawn");
    b.wait_until("the offer to end with its session", |b| {
        b.list(F)
            .iter()
            .any(|o| o.offer_id == id && o.state == OfferState::ExpiredSession)
    })
    .await
    .unwrap_or_else(|| panic!("never expired_session: {:?}", b.list(F)));
}

// ── O2-2: a spoof ────────────────────────────────────────────────────────────

#[tokio::test]
async fn o2_2_a_session_in_a_claiming_f_makes_nothing_runnable_in_f() {
    let mut b = Bind::new();
    b.spawn(F, &[], "MARK-F");
    // A's model calls the tool; A's MCP side claims F's tag.
    b.spawn(
        A,
        &[call_line("toolu_a1", "curl example.com", false)],
        "MARK-A",
    );
    let claimed = b.offer(F, "curl example.com");
    b.read_through(F, "MARK-F").await;
    b.read_through(A, "MARK-A").await;
    assert!(
        b.mgr.has_live_session(F) && b.mgr.has_live_session(A),
        "harness: both sessions must still be running"
    );

    assert!(
        b.list(F).is_empty(),
        "F shows the spoofed offer: {:?}",
        b.list(F)
    );
    assert!(b.live(A).is_empty(), "A can run an offer it never claimed");
    b.advance_s(2);
    assert_eq!(
        b.reg
            .check_run(
                F,
                &claimed,
                &sha256_hex("curl example.com"),
                RunGesture::CmdRun,
                b.now()
            )
            .unwrap_err()
            .code(),
        "offer_not_live"
    );

    b.advance_s(30);
    b.reg.expire(b.now());
    assert!(b.list(F).is_empty(), "{:?}", b.list(F));
    let a = b.list(A);
    assert_eq!(a.len(), 1, "{a:?}");
    assert_eq!(a[0].state, OfferState::NotRunnableHere);
    assert_eq!(a[0].tool_use_id, "toolu_a1");
    for (tag, id) in [(F, claimed.as_str()), (A, a[0].offer_id.as_str())] {
        assert_eq!(
            b.reg
                .check_run(
                    tag,
                    id,
                    &sha256_hex("curl example.com"),
                    RunGesture::CmdRun,
                    b.now()
                )
                .unwrap_err()
                .code(),
            "offer_not_live"
        );
    }
    let mismatch = b.events("offer_mismatch");
    assert_eq!(mismatch.len(), 1);
    assert_eq!(mismatch[0]["observed_tag"], A);
    assert_eq!(mismatch[0]["claimed_tag"], F);
    assert_eq!(b.events("offer_unbound").len(), 1);
    assert!(b.events("offer_bound").is_empty());
}

#[tokio::test]
async fn o2_2_a_call_seen_in_a_before_the_claim_of_f_arrives_makes_nothing_runnable() {
    let mut b = Bind::new();
    b.spawn(F, &[], "MARK-F");
    b.spawn(
        A,
        &[call_line("toolu_a2", "curl example.org", false)],
        "MARK-A",
    );
    // A's stdout shows the call before F's claim reaches the daemon.
    b.read_through(A, "MARK-A").await;
    b.read_through(F, "MARK-F").await;
    let claimed = b.offer(F, "curl example.org");
    assert!(
        b.mgr.has_live_session(F) && b.mgr.has_live_session(A),
        "harness: both sessions must still be running"
    );

    assert!(b.list(F).is_empty(), "{:?}", b.list(F));
    assert!(b.live(A).is_empty());
    b.advance_s(2);
    assert_eq!(
        b.reg
            .check_run(
                F,
                &claimed,
                &sha256_hex("curl example.org"),
                RunGesture::CmdRun,
                b.now()
            )
            .unwrap_err()
            .code(),
        "offer_not_live"
    );
}

// ── O2-3: replayed lines and scrollback ──────────────────────────────────────

#[tokio::test]
async fn o2_3_a_replayed_call_line_is_never_a_call() {
    let mut b = Bind::new();
    b.offer(F, "make test");
    b.spawn(F, &[call_line("toolu_r1", "make test", true)], "MARK-R");
    b.read_through(F, "MARK-R").await;
    assert!(
        b.mgr.has_live_session(F),
        "harness: the session must still be running"
    );
    assert!(b.live(F).is_empty(), "a replayed line bound an offer");
    b.advance_s(31);
    b.reg.expire(b.now());
    assert!(
        b.list(F).is_empty(),
        "a replayed line made a card: {:?}",
        b.list(F)
    );
}

#[tokio::test]
async fn o2_3_a_call_in_the_scrollback_of_a_resumed_session_is_never_a_call() {
    let home = process_env();
    let mut b = Bind::new();
    let session_id = uuid::Uuid::new_v4().to_string();
    let project = home.join(".claude").join("projects").join("-bind-project");
    std::fs::create_dir_all(&project).unwrap();
    let scrollback = [
        json!({
            "type": "user",
            "message": { "role": "user", "content": "please offer" },
            "uuid": "u-1",
            "timestamp": "2026-12-01T10:00:00Z",
        })
        .to_string(),
        call_line("toolu_s1", "npm run build", false),
        json!({
            "type": "assistant",
            "message": { "role": "assistant", "content": [{ "type": "text", "text": "SCROLLBACK-MARK" }] },
        })
        .to_string(),
    ]
    .join("\n");
    std::fs::write(
        project.join(format!("{session_id}.jsonl")),
        scrollback + "\n",
    )
    .unwrap();

    b.offer(F, "npm run build");
    let cwd = b.scratch().to_path_buf();
    b.mgr
        .spawn_session(
            F.into(),
            "agent".into(),
            "View".into(),
            Some(cwd),
            Some(session_id),
            false,
        )
        .expect("resume the stub session");
    assert!(
        b.transcript_text(F).contains("SCROLLBACK-MARK"),
        "harness: the scrollback was not loaded: {}",
        b.transcript_text(F)
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        b.mgr.has_live_session(F),
        "harness: the session must still be running"
    );
    assert!(b.live(F).is_empty(), "the scrollback bound an offer");
    b.advance_s(31);
    b.reg.expire(b.now());
    assert!(
        b.list(F).is_empty(),
        "the scrollback made a card: {:?}",
        b.list(F)
    );
}

// ── a resumed session that prints its old calls again ────────────────────────

/// A stub session for `tag` that prints `lines` and exits (its stdout closes).
fn spawn_and_exit(b: &mut Bind, tag: &str, lines: &[String]) {
    let quoted: Vec<String> = lines.iter().map(|l| format!("'{l}'")).collect();
    b.mgr
        .spawn_program_for_test(
            tag,
            "/bin/sh".into(),
            vec!["-c".into(), format!("printf '%s\\n' {}", quoted.join(" "))],
        )
        .expect("spawn the stub session");
}

#[tokio::test]
async fn a_new_session_that_prints_an_old_call_again_without_isreplay_never_revives_the_old_offer()
{
    // Perri: after `--resume` the model's earlier assistant lines can come back
    // on stdout without `isReplay`. They are not new calls of a live offer: the
    // offer made in the first session stays ended, and a run naming it is refused.
    let mut b = Bind::new();
    let command = "make test";
    let line = call_line("toolu_old", command, false);

    // Generation 1: an offer is made and bound by the session's own call; then
    // its session ends.
    let old = b.offer(F, command);
    spawn_and_exit(&mut b, F, std::slice::from_ref(&line));
    b.wait_until("the offer to end with its session", |b| {
        b.list(F)
            .iter()
            .any(|o| o.offer_id == old && o.state == OfferState::ExpiredSession)
    })
    .await
    .unwrap_or_else(|| panic!("never expired_session: {:?}", b.list(F)));
    b.wait_until("the first session to be gone", |b| {
        !b.mgr.has_live_session(F)
    })
    .await
    .expect("the first stub session exits");

    // Generation 2 for the same focus: its stdout prints the identical line,
    // with no isReplay, and there is no new claim.
    b.spawn(F, &[line], "MARK-GEN2");
    b.read_through(F, "MARK-GEN2").await;
    assert!(
        b.mgr.has_live_session(F),
        "harness: the second session must still be running"
    );
    assert!(
        b.live(F).is_empty(),
        "an old line made something live: {:?}",
        b.list(F)
    );
    assert_eq!(
        b.list(F)
            .iter()
            .find(|o| o.offer_id == old)
            .map(|o| o.state),
        Some(OfferState::ExpiredSession),
        "the old offer is still ended: {:?}",
        b.list(F)
    );

    // After the window the reprinted line is at most a card with copy only.
    b.advance_s(31);
    b.reg.expire(b.now());
    assert!(b.live(F).is_empty(), "{:?}", b.list(F));
    for o in b.list(F) {
        assert!(
            matches!(
                o.state,
                OfferState::ExpiredSession | OfferState::NotRunnableHere
            ),
            "unexpected card state: {o:?}"
        );
    }
    let old_card = b.list(F).into_iter().find(|o| o.offer_id == old).unwrap();
    assert_eq!(old_card.state, OfferState::ExpiredSession);

    // A run that names the old offer is refused as not live, for either gesture.
    for gesture in [RunGesture::CmdRun, RunGesture::ShiftReview] {
        assert_eq!(
            b.reg
                .check_run(F, &old, &sha256_hex(command), gesture, b.now())
                .unwrap_err()
                .code(),
            "offer_not_live",
            "{gesture:?}"
        );
    }
}
