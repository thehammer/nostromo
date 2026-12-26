//! Archiving mail is reachable only from a human gesture in the Mac app (spec
//! W6, AC36): no MCP tool may offer to archive, move, delete, send or undo
//! mail, in the static catalogue or in a daemon-hosted `tools/list`.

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

/// Every `fred.*` tool that has been reviewed as unable to change mail.
const REVIEWED_FRED_TOOLS: [&str; 5] = [
    "fred.list_unread_emails",
    "fred.list_calendar_events",
    "fred.get_state",
    "fred.list_slack",
    "fred.read_slack_conversation",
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

fn assert_no_mail_write(tools: &[Value], list: &str) {
    for tool in tools {
        let name = tool["name"].as_str().expect("a tool name");
        let description = tool["description"].as_str().unwrap_or_default();
        assert!(
            !offers_a_mail_write(name, description),
            "{list} offers a mail write in {name}: {description:?}. {WHY}"
        );
    }
    let fred: BTreeSet<&str> = tools
        .iter()
        .filter_map(|t| t["name"].as_str())
        .filter(|n| n.starts_with("fred"))
        .collect();
    assert_eq!(
        fred,
        BTreeSet::from(REVIEWED_FRED_TOOLS),
        "the fred.* tools in {list} changed; review them. {WHY}"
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
    let stream = UnixStream::connect(&socket_path).await.unwrap();
    let (read_half, mut writer) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    write_frame(&mut writer, &json!({"type":"hello","pty_id":"cody-x"})).await;
    write_frame(
        &mut writer,
        &json!({
            "jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"t","version":"0"}}
        }),
    )
    .await;
    let _ = read_frame(&mut reader).await;

    write_frame(
        &mut writer,
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
    )
    .await;
    let resp = read_frame(&mut reader).await;
    let tools = resp["result"]["tools"].as_array().expect("a tools array");
    assert_no_mail_write(tools, "the daemon's tools/list");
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
