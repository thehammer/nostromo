//! Archiving mail is reachable only from a human gesture in the Mac app (spec
//! W6, AC36): no MCP tool may offer to archive, move, delete, send or undo
//! mail, in the static catalogue or in a daemon-hosted `tools/list`, and a
//! guessed name for one is unknown to `tools/call`.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use nostromo::ipc::pane_registry::PaneRegistry;
use nostromo::ipc::protocol::ServerMsg;
use nostromo::ipc::SessionManager;
use nostromo::mcp::tools::tool_descriptors;
use nostromo::mcp::{
    DaemonMcpBackend, McpServer, McpSharedState, PerriDaemonState, TicketRegistryState,
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::broadcast;

const WHY: &str = "Agent-driven mail archive (or move, delete, send, undo) is not allowed: \
                   only a human gesture in the Mac app may do it. It needs its own PRD first.";

/// Every advertised tool that [`touches_mail_or_calendar`], each reviewed as
/// unable to change mail. A new entry needs that review first.
const REVIEWED_MAIL_AND_CALENDAR_TOOLS: [&str; 10] = [
    "fred.list_unread_emails",
    "fred.list_calendar_events",
    "fred.get_state",
    "fred.list_slack",
    "fred.read_slack_conversation",
    // Reports the unread-mail count in its view summaries. Read only.
    "nostromo.list_views",
    // The rest are selected by incidental wording and deal with neither.
    // Refuses "mail/calendar/notes" focuses.
    "nostromo.claim_pr",
    // "unless the user later invites you to follow it" (a terminal).
    "nostromo.request_remote_shell",
    // These two answer errors as `{ error, message }`.
    "huey.check_project",
    "teri.publish_picks",
];

/// Whole words, in a name or a description, that select a tool for review.
const MAIL_AND_CALENDAR_WORDS: &[&str] = &[
    "fred",
    "mail",
    "mails",
    "email",
    "emails",
    "inbox",
    "inboxes",
    "mailbox",
    "mailboxes",
    "gmail",
    "outlook",
    "unread",
    "message",
    "messages",
    "calendar",
    "calendars",
    "meeting",
    "meetings",
    "appointment",
    "appointments",
    "invite",
    "invites",
    "invitation",
    "invitations",
];

/// Also matched inside a name's words, so `nostromo.sendmail` is selected.
const MAIL_AND_CALENDAR_NAME_PARTS: [&str; 4] = ["fred", "mail", "inbox", "calendar"];

/// Tools allowed to have `archive` or `undo` in their name.
const UNRELATED_ARCHIVE_OR_UNDO_TOOLS: [&str; 1] = [
    // Archives a finished Mother job; nothing to do with mail.
    "mother.archive_job",
];

/// Names an agent might guess for the Mac app's archive and undo gestures.
const GUESSED_MAIL_WRITE_TOOLS: &[&str] = &[
    "nostromo.fred_archive",
    "nostromo.fred_undo_archive",
    "nostromo.archive_email",
    "fred.archive",
    "fred.undo",
    "fred.archive_email",
    "fred.undo_archive",
    "fred.archive_mail",
    "fred.move_email",
    "fred.delete_email",
    "fred.send_email",
    "fred_archive",
    "mail.archive",
];

const MAIL_VERBS: &[&str] = &[
    "archive",
    "archives",
    "archived",
    "archiving",
    "unarchive",
    "unarchives",
    "unarchived",
    "unarchiving",
    "move",
    "moves",
    "moved",
    "moving",
    "delete",
    "deletes",
    "deleted",
    "deleting",
    "trash",
    "trashes",
    "trashed",
    "trashing",
    "send",
    "sends",
    "sent",
    "sending",
    "undo",
    "undoes",
    "undone",
    "undoing",
];

const MAIL_NOUNS: &[&str] = &["mail", "mails", "email", "emails", "inbox", "mailbox"];

fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

fn has_any(words: &[String], wanted: &[&str]) -> bool {
    words.iter().any(|w| wanted.contains(&w.as_str()))
}

/// A verb counts only beside a mail noun: in the name (where the `fred`
/// namespace also counts), or in one sentence of the description.
fn offers_a_mail_write(name: &str, description: &str) -> bool {
    let name = words(name);
    let by_name =
        has_any(&name, MAIL_VERBS) && (has_any(&name, MAIL_NOUNS) || has_any(&name, &["fred"]));
    by_name
        || description.split(['.', ';', '!', '?', '\n']).any(|s| {
            let s = words(s);
            has_any(&s, MAIL_VERBS) && has_any(&s, MAIL_NOUNS)
        })
}

fn touches_mail_or_calendar(name: &str, description: &str) -> bool {
    let name = words(name);
    let by_name_part = name
        .iter()
        .any(|w| MAIL_AND_CALENDAR_NAME_PARTS.iter().any(|p| w.contains(p)));
    by_name_part
        || has_any(&name, MAIL_AND_CALENDAR_WORDS)
        || has_any(&words(description), MAIL_AND_CALENDAR_WORDS)
}

fn has_unreviewed_archive_or_undo_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    (lower.contains("archive") || lower.contains("undo"))
        && !UNRELATED_ARCHIVE_OR_UNDO_TOOLS.contains(&name)
}

fn assert_no_mail_write(tools: &[Value], list: &str) {
    let mut selected = BTreeSet::new();
    for tool in tools {
        let name = tool["name"].as_str().expect("a tool name");
        let description = tool["description"].as_str().unwrap_or_default();
        assert!(
            !offers_a_mail_write(name, description),
            "{list} offers a mail write in {name}: {description:?}. {WHY}"
        );
        assert!(
            !has_unreviewed_archive_or_undo_name(name),
            "{list} offers {name}, an archive or undo tool. {WHY}"
        );
        if touches_mail_or_calendar(name, description) {
            selected.insert(name);
        }
    }
    assert_eq!(
        selected,
        BTreeSet::from(REVIEWED_MAIL_AND_CALENDAR_TOOLS),
        "the mail and calendar tools in {list} changed; review them. {WHY}"
    );
}

// `$HOME` points at a tempdir so the daemon-hosted server never reads the real
// `~/.nostromo`.
static HOME_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

struct HomeOverride {
    _lock: MutexGuard<'static, ()>,
    _dir: TempDir,
    previous: Option<OsString>,
}

impl HomeOverride {
    fn new() -> Self {
        let lock = HOME_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = TempDir::new().expect("tempdir for $HOME override");
        std::fs::create_dir_all(dir.path().join(".nostromo")).unwrap();
        let previous = std::env::var_os("HOME");
        std::env::set_var("HOME", dir.path());
        Self {
            _lock: lock,
            _dir: dir,
            previous,
        }
    }
}

impl Drop for HomeOverride {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
    }
}

fn make_daemon_state(dir: &TempDir) -> McpSharedState {
    let pane_registry = Arc::new(Mutex::new(PaneRegistry::with_store_path(
        dir.path().join("panes.json"),
    )));
    let session_mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
        dir.path().join("sessions.json"),
    )));
    let (broadcast_tx, _rx) = broadcast::channel::<ServerMsg>(64);
    McpSharedState::for_daemon(DaemonMcpBackend {
        pane_registry,
        session_mgr,
        broadcast_tx,
        perri: PerriDaemonState::default(),
        decisions: Arc::new(Mutex::new(
            nostromo::ipc::decisions::DecisionRegistry::default(),
        )),
        tickets: TicketRegistryState::default(),
        tracker: Default::default(),
        terminals: nostromo::terminal::TerminalAgentApi::in_memory(),
        pane_policy: Default::default(),
        visuals: Default::default(),
    })
}

async fn write_frame<W: AsyncWriteExt + Unpin>(w: &mut W, v: &Value) {
    let mut bytes = serde_json::to_vec(v).unwrap();
    bytes.push(b'\n');
    w.write_all(&bytes).await.unwrap();
}

async fn read_frame<R: tokio::io::AsyncRead + Unpin>(r: &mut BufReader<R>) -> Value {
    let mut line = String::new();
    r.read_line(&mut line).await.unwrap();
    serde_json::from_str(line.trim()).expect("response should be valid JSON")
}

async fn connect(
    socket_path: &std::path::Path,
    tag: &str,
) -> (
    BufReader<tokio::net::unix::OwnedReadHalf>,
    tokio::net::unix::OwnedWriteHalf,
) {
    let stream = UnixStream::connect(socket_path).await.unwrap();
    let (read_half, mut writer) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    write_frame(&mut writer, &json!({"type":"hello","pty_id": tag})).await;
    write_frame(
        &mut writer,
        &json!({
            "jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"t","version":"0"}}
        }),
    )
    .await;
    let _ = read_frame(&mut reader).await;
    (reader, writer)
}

#[test]
fn the_static_tool_catalogue_offers_no_mail_write() {
    assert_no_mail_write(&tool_descriptors(), "the static catalogue");
}

#[tokio::test]
async fn a_daemon_hosted_tools_list_offers_no_mail_write() {
    let _home = HomeOverride::new();
    let dir = TempDir::new().unwrap();
    let socket_path = dir.path().join("mcp-daemon.sock");
    let _server = McpServer::bind(socket_path.clone(), make_daemon_state(&dir))
        .await
        .unwrap();
    let (mut reader, mut writer) = connect(&socket_path, "cody-x").await;

    write_frame(
        &mut writer,
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
    )
    .await;
    let resp = read_frame(&mut reader).await;
    let tools = resp["result"]["tools"].as_array().expect("a tools array");
    assert_no_mail_write(tools, "the daemon's tools/list");
}

#[tokio::test]
async fn calling_a_guessed_mail_write_tool_is_an_unknown_tool_error() {
    let _home = HomeOverride::new();
    let dir = TempDir::new().unwrap();
    let socket_path = dir.path().join("mcp-daemon.sock");
    let _server = McpServer::bind(socket_path.clone(), make_daemon_state(&dir))
        .await
        .unwrap();

    // Fred's own session has the widest mail access, so it is tried too.
    for tag in ["cody-x", "fred"] {
        let (mut reader, mut writer) = connect(&socket_path, tag).await;
        for (i, name) in GUESSED_MAIL_WRITE_TOOLS.iter().enumerate() {
            write_frame(
                &mut writer,
                &json!({
                    "jsonrpc":"2.0","id": 10 + i as i64,"method":"tools/call",
                    "params":{"name": name, "arguments": {}}
                }),
            )
            .await;
            let resp = read_frame(&mut reader).await;
            assert_eq!(resp["error"]["code"], -32601, "{tag} {name}: {resp}. {WHY}");
            assert_eq!(
                resp["error"]["message"],
                format!("Unknown tool: {name}"),
                "{tag} {name}: {resp}. {WHY}"
            );
            assert!(
                resp.get("result").is_none(),
                "{tag} {name} must not succeed: {resp}. {WHY}"
            );
        }
    }
}

#[test]
fn the_selector_catches_mail_and_calendar_tools_under_any_name() {
    for (name, description) in [
        ("nostromo.peek", "Returns the user's calendar."),
        ("nostromo.peek", "Returns the user's inbox."),
        ("nostromo.peek", "Lists today's meetings."),
        ("nostromo.tidy", "Moves a message to another folder."),
        ("nostromo.sendmail", ""),
        ("fred.anything", ""),
    ] {
        assert!(
            touches_mail_or_calendar(name, description),
            "{name}: {description:?} must be selected for review"
        );
    }
    assert!(!touches_mail_or_calendar(
        "nostromo.tracker",
        "Errors: board_unreadable."
    ));
}

#[test]
fn an_archive_or_undo_name_is_refused_unless_allowed_by_exact_name() {
    for name in [
        "nostromo.fred_unarchive",
        "nostromo.undo_last",
        "mother.archive_jobs",
    ] {
        assert!(has_unreviewed_archive_or_undo_name(name), "{name}");
    }
    assert!(!has_unreviewed_archive_or_undo_name("mother.archive_job"));
}

#[test]
fn the_matcher_catches_a_mail_write_and_ignores_other_tools() {
    assert!(offers_a_mail_write("fred_archive_email", ""), "{WHY}");
    assert!(offers_a_mail_write("fred.undo", ""), "{WHY}");
    assert!(
        offers_a_mail_write("nostromo.tidy", "Archives a message out of the inbox."),
        "{WHY}"
    );
    assert!(!offers_a_mail_write(
        "mother.archive_job",
        "Archive a terminal-state Mother job by id."
    ));
    assert!(!offers_a_mail_write(
        "perri.defer_pr",
        "Never sent to GitHub. The mail focus is unaffected."
    ));
}
