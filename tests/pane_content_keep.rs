//! What the daemon does with an agent's `json_snapshot` and what it keeps
//! (A2UI adoption, slice 1: "State and replay").
//!
//! Through the real tool (`nostromo.set_pane_content`) over a daemon-hosted MCP
//! state with a store-backed pane registry, no sockets: the frames the tool
//! broadcasts are read from the daemon's broadcast channel, and restarts are
//! modelled by loading a new registry from the same store path.
//!
//! * The frame carries the agent's `value` unchanged and the interface the
//!   DAEMON built from it; anything else the agent sent along is ignored.
//! * The interface version bumps when the built interface changes and stays
//!   when it does not; it only goes up, across panes and across a restart.
//! * Over the data-model limit the call is refused as `too_large` and nothing
//!   moves: no frame, kept content, layout or source binding.
//! * The surface id of the interface is unique per (focus, pane) and stable.
//! * What is kept survives a reload with its author's stamp and version, one
//!   private file per pane named by a hash; it goes (memory and file) when the
//!   pane is reset, closed, removed, bound to a source, or given other content.
//! * The content directory is private (0700), and nothing in it the daemon
//!   cannot manage survives a load: stray files, temp files, damaged and
//!   newer-format records are deleted; a pane's file goes when its content
//!   does, even when the record was never loaded.
//!
//! "Nothing was broadcast" is proven with a barrier: a frame with no content
//! published after the call on the same ordered channel, read to its end.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use nostromo::a2ui::{build_json_snapshot_interface, MAX_DATA_MODEL_BYTES};
use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::pane_content_store::StoredContent;
use nostromo::ipc::pane_registry::{PaneRegistry, SplitPosition};
use nostromo::ipc::peer::SensitiveTags;
use nostromo::ipc::protocol::{
    DescribedInterfaceWire, PaneAuthor, PaneContentWire, PaneTree, ServerMsg, SplitDirection,
};
use nostromo::ipc::SessionManager;
use nostromo::mcp::tools::{dispatch, ToolResult};
use nostromo::mcp::{DaemonMcpBackend, McpSharedState, PaneWritePolicy, PerriDaemonState};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::broadcast;

const QUEUE_SOURCE: &str = "perri.list_pr_queue";

fn isolate_home() {
    static HOME: OnceLock<TempDir> = OnceLock::new();
    HOME.get_or_init(|| {
        let dir = TempDir::new().expect("tempdir for $HOME");
        std::fs::create_dir_all(dir.path().join(".nostromo")).unwrap();
        std::env::set_var("HOME", dir.path());
        dir
    });
}

// ── the daemon under test ─────────────────────────────────────────────────────

struct Daemon {
    state: McpSharedState,
    panes: Arc<Mutex<PaneRegistry>>,
    tags: SensitiveTags,
    tx: broadcast::Sender<ServerMsg>,
    rx: broadcast::Receiver<ServerMsg>,
}

fn store_path(dir: &Path) -> PathBuf {
    dir.join("daemon-panes.json")
}

fn content_dir(dir: &Path) -> PathBuf {
    dir.join("pane-content")
}

/// A daemon over the pane store in `dir` (a second one over the same `dir` is
/// the daemon after a restart).
fn daemon(dir: &Path) -> Daemon {
    daemon_over(dir, PaneRegistry::with_store_path(store_path(dir)))
}

fn daemon_over(dir: &Path, registry: PaneRegistry) -> Daemon {
    isolate_home();
    let panes = Arc::new(Mutex::new(registry));
    let session_mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
        dir.join("session-ids.json"),
    )));
    let tags = session_mgr.lock().unwrap().sensitive_tags();
    let (tx, rx) = broadcast::channel(256);
    let backend = DaemonMcpBackend {
        pane_registry: Arc::clone(&panes),
        session_mgr,
        broadcast_tx: tx.clone(),
        perri: PerriDaemonState::default(),
        decisions: Arc::new(Mutex::new(DecisionRegistry::default())),
        tickets: Default::default(),
        tracker: Default::default(),
        terminals: nostromo::terminal::TerminalAgentApi::in_memory(),
        pane_policy: PaneWritePolicy::default(),
        visuals: Default::default(),
    };
    Daemon {
        state: McpSharedState::for_daemon(backend),
        panes,
        tags,
        tx,
        rx,
    }
}

/// What the tool broadcast as pane content.
#[derive(Debug, Clone)]
struct Sent {
    tag: String,
    pane_id: String,
    content: PaneContentWire,
    author: Option<PaneAuthor>,
}

impl Sent {
    fn interface(&self) -> &DescribedInterfaceWire {
        match &self.content {
            PaneContentWire::JsonSnapshot {
                interface: Some(i), ..
            } => i,
            other => panic!("not a json_snapshot with an interface: {other:?}"),
        }
    }

    fn value(&self) -> &Value {
        match &self.content {
            PaneContentWire::JsonSnapshot { value, .. } => value,
            other => panic!("not a json_snapshot: {other:?}"),
        }
    }
}

impl Daemon {
    /// A focus with a `notes` pane beside the REPL.
    fn seed(&self, tag: &str) {
        let mut reg = self.panes.lock().unwrap();
        reg.init_focus(tag);
        reg.create_pane(tag, "notes", SplitPosition::Right, "repl")
            .unwrap();
    }

    fn add_pane(&self, tag: &str, pane: &str) {
        self.panes
            .lock()
            .unwrap()
            .create_pane(tag, pane, SplitPosition::Below, "repl")
            .unwrap();
    }

    async fn call(&self, caller: &str, tool: &str, args: Value) -> Value {
        match dispatch(tool, Some(&args), &self.state, Some(caller)).await {
            ToolResult::Ok(content) => {
                serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap()
            }
            _ => panic!("{tool} was refused by the dispatcher"),
        }
    }

    /// `caller` pushes `content` into `view`'s `pane`; the tool's reply.
    async fn push_content(&self, caller: &str, view: &str, pane: &str, content: Value) -> Value {
        self.call(
            caller,
            "nostromo.set_pane_content",
            json!({ "view_id": view, "pane_id": pane, "content": content }),
        )
        .await
    }

    /// `tag` pushes `value` as a json_snapshot into its own `pane`; the reply.
    async fn push_in(&self, tag: &str, pane: &str, value: Value) -> Value {
        self.push_content(
            tag,
            tag,
            pane,
            json!({ "type": "json_snapshot", "value": value }),
        )
        .await
    }

    /// `tag` pushes `value` into its own `notes` pane and it works.
    async fn push(&self, tag: &str, value: Value) {
        let out = self.push_in(tag, "notes", value).await;
        assert_eq!(out["ok"], true, "{out}");
    }

    /// Everything broadcast as pane content since the last call, read through
    /// a barrier frame published now.
    async fn published(&mut self) -> Vec<Sent> {
        let barrier = format!("barrier-{}", self.tx.len());
        let _ = self.tx.send(ServerMsg::Error {
            message: barrier.clone(),
        });
        let mut sent = Vec::new();
        loop {
            match self.rx.recv().await.expect("the broadcast channel") {
                ServerMsg::Error { message } if message == barrier => return sent,
                ServerMsg::PaneContent {
                    tag,
                    pane_id,
                    content,
                    author,
                    ..
                } => sent.push(Sent {
                    tag,
                    pane_id,
                    content,
                    author,
                }),
                _ => {}
            }
        }
    }

    /// The one frame the last call broadcast.
    async fn the_frame(&mut self) -> Sent {
        let mut sent = self.published().await;
        assert_eq!(sent.len(), 1, "{sent:?}");
        sent.remove(0)
    }

    fn kept(&self, tag: &str, pane: &str) -> Option<StoredContent> {
        self.panes
            .lock()
            .unwrap()
            .agent_content_for(tag, pane)
            .cloned()
    }

    fn file_of(&self, tag: &str, pane: &str) -> PathBuf {
        self.panes
            .lock()
            .unwrap()
            .agent_content_file(tag, pane)
            .expect("a store-backed registry keeps files")
    }

    fn replayed(&self) -> Vec<Value> {
        self.panes
            .lock()
            .unwrap()
            .stored_agent_contents()
            .iter()
            .map(|f| serde_json::to_value(f).unwrap())
            .collect()
    }
}

/// The files kept under `<store dir>/pane-content/`.
fn kept_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(content_dir(dir)) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries.map(|e| e.unwrap().path()).collect();
    files.sort();
    files
}

/// A single-string value whose drawn data model serializes to `target` bytes.
fn string_drawn_at(target: usize) -> Value {
    let drawn = |v: &Value| -> usize {
        let i = build_json_snapshot_interface("cody-1", "notes", v, 1).unwrap();
        serde_json::to_vec(&i.messages[2]["updateDataModel"]["value"])
            .unwrap()
            .len()
    };
    let overhead = drawn(&json!(""));
    json!("a".repeat(target - overhead))
}

fn over_the_limit() -> Value {
    string_drawn_at(MAX_DATA_MODEL_BYTES + 1)
}

fn ordinary(tag: &str) -> PaneAuthor {
    PaneAuthor {
        tag: tag.into(),
        local_only: false,
    }
}

/// `repl` beside `ids`.
fn side_by_side(ids: &[&str]) -> Value {
    let mut children = vec![PaneTree::Leaf {
        pane_id: "repl".into(),
    }];
    children.extend(ids.iter().map(|id| PaneTree::Leaf {
        pane_id: (*id).into(),
    }));
    let ratios = vec![1.0 / children.len() as f32; children.len()];
    json!({ "tree": PaneTree::Split {
        direction: SplitDirection::Horizontal,
        children,
        ratios,
    } })
}

// ── the frame ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_json_snapshot_push_is_broadcast_with_the_agents_value_and_the_interface_the_daemon_built(
) {
    let dir = TempDir::new().unwrap();
    let mut d = daemon(dir.path());
    d.seed("cody-1");
    let value = json!({ "queue": 12, "a": ["x", "y"], "ok": true });

    d.push("cody-1", value.clone()).await;
    let frame = d.the_frame().await;

    assert_eq!(
        (frame.tag.as_str(), frame.pane_id.as_str()),
        ("cody-1", "notes")
    );
    assert_eq!(*frame.value(), value, "the agent's value is sent as it was");
    let interface = frame.interface();
    let built =
        build_json_snapshot_interface("cody-1", "notes", &value, interface.version).unwrap();
    assert_eq!(*interface, built, "the interface is the daemon's own build");
    assert_eq!(frame.author, Some(ordinary("cody-1")));
}

#[tokio::test]
async fn an_interface_the_agent_sends_along_is_ignored_and_the_frame_carries_the_daemons() {
    let dir = TempDir::new().unwrap();
    let mut d = daemon(dir.path());
    d.seed("cody-1");
    let value = json!({ "a": 1 });

    let out = d
        .push_content(
            "cody-1",
            "cody-1",
            "notes",
            json!({
                "type": "json_snapshot",
                "value": value,
                "interface": { "version": 99, "messages": [{ "version": "1.0", "evil": true }] },
                "messages": [{ "createSurface": { "surfaceId": "other" } }],
                "components": [{ "id": "root", "component": "Button" }],
                "extra": "ignored",
            }),
        )
        .await;
    assert_eq!(out["ok"], true, "{out}");
    let frame = d.the_frame().await;

    assert_eq!(*frame.value(), value, "only `value` is the agent's");
    let interface = frame.interface();
    assert_ne!(interface.version, 99);
    assert_eq!(
        *interface,
        build_json_snapshot_interface("cody-1", "notes", &value, interface.version).unwrap()
    );
    let text = serde_json::to_string(interface).unwrap();
    assert!(!text.contains("evil") && !text.contains("Button"), "{text}");
    // And the kept content is the daemon's too.
    let kept = d.kept("cody-1", "notes").expect("kept");
    assert_eq!(kept.interface, *interface);
}

// ── the surface id ────────────────────────────────────────────────────────────

/// The `surfaceId` the three messages of `interface` all carry.
fn surface_id_of(interface: &DescribedInterfaceWire) -> String {
    let ids: Vec<&str> = ["createSurface", "updateComponents", "updateDataModel"]
        .iter()
        .zip(&interface.messages)
        .map(|(name, message)| message[name]["surfaceId"].as_str().expect("a surfaceId"))
        .collect();
    assert!(ids.iter().all(|id| *id == ids[0]), "{ids:?}");
    ids[0].to_string()
}

/// A2UI `agent_to_renderer.json`, `createSurface.surfaceId`: a string, "globally
/// unique for the renderer's lifetime"; the schema sets no character pattern.
/// The daemon's form is `pane-` and 64 lowercase hex digits.
fn is_allowed_surface_id(id: &str) -> bool {
    id.strip_prefix("pane-").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
    })
}

#[tokio::test]
async fn two_focuses_with_the_same_pane_id_draw_on_different_surfaces() {
    let dir = TempDir::new().unwrap();
    let mut d = daemon(dir.path());
    d.seed("cody-1");
    d.seed("cody-2");

    d.push("cody-1", json!({ "a": 1 })).await;
    let one = surface_id_of(d.the_frame().await.interface());
    d.push("cody-2", json!({ "a": 1 })).await;
    let two = surface_id_of(d.the_frame().await.interface());

    assert_ne!(one, two, "the same pane id in two focuses");
    for id in [&one, &two] {
        assert!(is_allowed_surface_id(id), "{id}");
        assert!(!id.contains("cody") && !id.contains("notes"), "{id}");
    }
    // And the stored copies carry them.
    let kept = |tag: &str| surface_id_of(&d.kept(tag, "notes").unwrap().interface);
    assert_eq!((kept("cody-1"), kept("cody-2")), (one, two));
}

#[tokio::test]
async fn a_panes_surface_id_is_the_same_across_a_second_push_and_a_restart() {
    let dir = TempDir::new().unwrap();
    let mut d = daemon(dir.path());
    d.seed("cody-1");
    d.push("cody-1", json!({ "a": 1 })).await;
    let first = surface_id_of(d.the_frame().await.interface());
    let file_stem = d
        .file_of("cody-1", "notes")
        .file_stem()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert_eq!(first, format!("pane-{file_stem}"), "one name for both");

    // A second push, of other data and of the same data.
    d.push("cody-1", json!({ "a": 2 })).await;
    let changed = d.the_frame().await;
    assert_eq!(surface_id_of(changed.interface()), first);
    d.push("cody-1", json!({ "a": 2 })).await;
    let same = d.the_frame().await;
    assert_eq!(surface_id_of(same.interface()), first);

    // A restart: the interface is rebuilt on load, replayed and re-pushed.
    drop(d);
    let mut after = daemon(dir.path());
    let replayed = after.kept("cody-1", "notes").expect("kept");
    assert_eq!(surface_id_of(&replayed.interface), first);
    after.push("cody-1", json!({ "a": 3 })).await;
    assert_eq!(surface_id_of(after.the_frame().await.interface()), first);
}

// ── versions ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn pushing_a_changed_value_bumps_the_version_and_pushing_the_same_value_keeps_it() {
    let dir = TempDir::new().unwrap();
    let mut d = daemon(dir.path());
    d.seed("cody-1");

    d.push("cody-1", json!({ "n": 1 })).await;
    let first = d.the_frame().await.interface().version;

    d.push("cody-1", json!({ "n": 1 })).await;
    let again = d.the_frame().await.interface().version;
    assert_eq!(again, first, "the same value is the same interface version");

    d.push("cody-1", json!({ "n": 2 })).await;
    let changed = d.the_frame().await.interface().version;
    assert!(changed > first, "{changed} should be above {first}");

    // Going back to an earlier value is a change too: versions never repeat.
    d.push("cody-1", json!({ "n": 1 })).await;
    let back = d.the_frame().await.interface().version;
    assert!(back > changed, "{back} should be above {changed}");
}

#[tokio::test]
async fn the_same_values_key_order_in_the_push_does_not_bump_the_version() {
    let dir = TempDir::new().unwrap();
    let mut d = daemon(dir.path());
    d.seed("cody-1");

    d.push("cody-1", serde_json::from_str(r#"{"a":1,"b":2}"#).unwrap())
        .await;
    let first = d.the_frame().await.interface().version;
    d.push("cody-1", serde_json::from_str(r#"{"b":2,"a":1}"#).unwrap())
        .await;
    assert_eq!(d.the_frame().await.interface().version, first);
}

#[tokio::test]
async fn interface_versions_only_go_up_across_panes_and_focuses() {
    let dir = TempDir::new().unwrap();
    let mut d = daemon(dir.path());
    d.seed("cody-1");
    d.add_pane("cody-1", "other");
    d.seed("cody-2");

    let mut seen = Vec::new();
    for (tag, pane, n) in [
        ("cody-1", "notes", 1),
        ("cody-1", "other", 1),
        ("cody-2", "notes", 1),
        ("cody-1", "notes", 2),
        ("cody-2", "notes", 2),
    ] {
        let out = d.push_in(tag, pane, json!({ "n": n })).await;
        assert_eq!(out["ok"], true, "{out}");
        seen.push(d.the_frame().await.interface().version);
    }
    assert!(
        seen.windows(2).all(|w| w[0] < w[1]),
        "each new interface has a higher version than every one before: {seen:?}"
    );
}

// ── over the limit ────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_snapshot_over_the_limit_is_refused_and_changes_nothing() {
    let dir = TempDir::new().unwrap();
    let mut d = daemon(dir.path());
    d.seed("cody-1");
    d.push("cody-1", json!({ "kept": "this" })).await;
    let before_frame = d.the_frame().await;
    let kept_before = d.kept("cody-1", "notes").expect("kept");
    let file = d.file_of("cody-1", "notes");
    let file_before = std::fs::read(&file).unwrap();
    let tree_before = d.panes.lock().unwrap().get("cody-1").cloned();
    let replay_before = d.replayed();

    let out = d.push_in("cody-1", "notes", over_the_limit()).await;

    assert_eq!(out["error"], "too_large", "{out}");
    let detail = out["detail"].as_str().expect("a detail");
    assert!(
        detail.contains(&MAX_DATA_MODEL_BYTES.to_string()),
        "{detail}"
    );
    assert!(out.get("ok").is_none(), "{out}");
    assert!(
        d.published().await.is_empty(),
        "nothing was broadcast for a refused push"
    );
    assert_eq!(
        d.kept("cody-1", "notes"),
        Some(kept_before.clone()),
        "the kept content"
    );
    assert_eq!(kept_before.version, before_frame.interface().version);
    assert_eq!(std::fs::read(&file).unwrap(), file_before, "the kept file");
    assert_eq!(
        d.replayed(),
        replay_before,
        "what a late attach is replayed"
    );
    assert_eq!(
        d.panes.lock().unwrap().get("cody-1").cloned(),
        tree_before,
        "the layout"
    );

    // And the pane still takes a push that fits.
    d.push("cody-1", json!({ "kept": "next" })).await;
    assert_eq!(d.the_frame().await.value(), &json!({ "kept": "next" }));
}

#[tokio::test]
async fn a_snapshot_far_over_the_limit_is_refused_before_building_and_changes_nothing() {
    let dir = TempDir::new().unwrap();
    let mut d = daemon(dir.path());
    d.seed("cody-1");
    d.push("cody-1", json!({ "kept": "this" })).await;
    d.published().await;
    let kept_before = d.kept("cody-1", "notes").expect("kept");
    let file = d.file_of("cody-1", "notes");
    let file_before = std::fs::read(&file).unwrap();
    let replay_before = d.replayed();

    // Raw JSON over twice the limit: refused by the early check, in the two
    // shapes that matter (one huge string; a huge array of tiny ones).
    let far_over = [
        json!("a".repeat(MAX_DATA_MODEL_BYTES * 2 + 10)),
        json!({ "k": vec!["x"; MAX_DATA_MODEL_BYTES] }),
    ];
    for value in far_over {
        let out = d.push_in("cody-1", "notes", value).await;

        assert_eq!(out["error"], "too_large", "{out}");
        let detail = out["detail"].as_str().expect("a detail");
        assert!(
            detail.contains(&MAX_DATA_MODEL_BYTES.to_string()),
            "{detail}"
        );
        assert!(out.get("ok").is_none(), "{out}");
        assert!(d.published().await.is_empty(), "nothing was broadcast");
        assert_eq!(d.kept("cody-1", "notes"), Some(kept_before.clone()));
        assert_eq!(std::fs::read(&file).unwrap(), file_before, "the kept file");
        assert_eq!(d.replayed(), replay_before);
    }
}

#[tokio::test]
async fn a_first_snapshot_over_the_limit_is_refused_and_keeps_nothing() {
    let dir = TempDir::new().unwrap();
    let mut d = daemon(dir.path());
    d.seed("cody-1");

    let out = d.push_in("cody-1", "notes", over_the_limit()).await;

    assert_eq!(out["error"], "too_large", "{out}");
    assert!(d.published().await.is_empty());
    assert!(d.kept("cody-1", "notes").is_none());
    assert!(d.replayed().is_empty());
    assert!(kept_files(dir.path()).is_empty());
}

#[tokio::test]
async fn a_snapshot_exactly_at_the_limit_is_accepted() {
    let dir = TempDir::new().unwrap();
    let mut d = daemon(dir.path());
    d.seed("cody-1");

    d.push("cody-1", string_drawn_at(MAX_DATA_MODEL_BYTES))
        .await;

    let frame = d.the_frame().await;
    assert!(d.kept("cody-1", &frame.pane_id).is_some());
}

#[tokio::test]
async fn a_snapshot_over_the_limit_does_not_sever_the_panes_source_binding() {
    let dir = TempDir::new().unwrap();
    let mut d = daemon(dir.path());
    d.seed("cody-1");
    let bound_by = PaneAuthor {
        tag: "perri".into(),
        local_only: true,
    };
    d.panes.lock().unwrap().bind_source_authored(
        "cody-1",
        "notes",
        QUEUE_SOURCE,
        Some(json!({ "k": "v" })),
        Some(bound_by.clone()),
    );
    let binding_before = d
        .panes
        .lock()
        .unwrap()
        .binding_for("cody-1", "notes")
        .cloned();
    assert!(binding_before.is_some(), "set-up: the pane is bound");

    let out = d.push_in("cody-1", "notes", over_the_limit()).await;

    assert_eq!(out["error"], "too_large", "{out}");
    assert!(d.published().await.is_empty());
    assert_eq!(
        d.panes
            .lock()
            .unwrap()
            .binding_for("cody-1", "notes")
            .cloned(),
        binding_before,
        "a refused push leaves the binding exactly as it was"
    );
    assert!(d.kept("cody-1", "notes").is_none());
}

// ── what replaces a snapshot ──────────────────────────────────────────────────

#[tokio::test]
async fn other_content_pushed_after_a_snapshot_removes_the_kept_snapshot_from_memory_and_disk() {
    let contents = [
        json!({ "type": "text", "text": "plain" }),
        json!("a bare string is text"),
        json!({ "type": "loading" }),
        json!({ "type": "error", "message": "boom" }),
        json!({ "type": "pr_list", "items": [] }),
    ];
    for content in contents {
        let dir = TempDir::new().unwrap();
        let mut d = daemon(dir.path());
        d.seed("cody-1");
        d.push("cody-1", json!({ "a": 1 })).await;
        d.published().await;
        let file = d.file_of("cody-1", "notes");
        assert!(file.exists(), "set-up: the snapshot is on disk");

        let out = d
            .push_content("cody-1", "cody-1", "notes", content.clone())
            .await;
        assert_eq!(out["ok"], true, "{content}: {out}");
        assert_eq!(d.published().await.len(), 1, "{content}");

        assert!(
            d.kept("cody-1", "notes").is_none(),
            "{content}: still in memory"
        );
        assert!(!file.exists(), "{content}: still on disk");
        assert!(d.replayed().is_empty(), "{content}: still replayed");
        let after = daemon(dir.path());
        assert!(
            after.kept("cody-1", "notes").is_none(),
            "{content}: back after a reload"
        );
    }
}

#[tokio::test]
async fn a_snapshot_pushed_to_a_bound_pane_replaces_the_binding_and_is_kept() {
    let dir = TempDir::new().unwrap();
    let mut d = daemon(dir.path());
    d.seed("cody-1");
    d.panes
        .lock()
        .unwrap()
        .bind_source("cody-1", "notes", QUEUE_SOURCE);

    d.push("cody-1", json!({ "a": 1 })).await;

    assert!(d.the_frame().await.interface().version > 0);
    assert!(d
        .panes
        .lock()
        .unwrap()
        .binding_for("cody-1", "notes")
        .is_none());
    assert!(d.kept("cody-1", "notes").is_some());
}

// ── panes that are not kept ───────────────────────────────────────────────────

#[tokio::test]
async fn a_snapshot_for_a_pane_that_is_not_in_the_layout_is_broadcast_and_not_kept() {
    let dir = TempDir::new().unwrap();
    let mut d = daemon(dir.path());
    d.seed("cody-1");

    for (tag, pane) in [
        ("cody-1", "ghost"), // a pane the focus does not have
        ("cody-1", "repl"),  // the REPL is never kept
        ("cody-9", "notes"), // a focus that has no layout at all
    ] {
        let out = d.push_in(tag, pane, json!({ "a": 1 })).await;
        assert_eq!(out["ok"], true, "{tag}/{pane}: {out}");
        let frame = d.the_frame().await;
        assert_eq!((frame.tag.as_str(), frame.pane_id.as_str()), (tag, pane));
        assert_eq!(*frame.value(), json!({ "a": 1 }), "{tag}/{pane}");
        assert!(d.kept(tag, pane).is_none(), "{tag}/{pane}: kept");
    }
    assert!(d.replayed().is_empty());
    assert!(
        kept_files(dir.path()).is_empty(),
        "{:?}",
        kept_files(dir.path())
    );
}

#[test]
fn the_registry_reports_whether_a_snapshot_was_kept() {
    let dir = TempDir::new().unwrap();
    let mut reg = PaneRegistry::with_store_path(store_path(dir.path()));
    reg.init_focus("cody-1");
    reg.create_pane("cody-1", "notes", SplitPosition::Right, "repl")
        .unwrap();
    let by = ordinary("cody-1");

    let (wire, kept) = reg
        .store_agent_snapshot("cody-1", "notes", json!({ "a": 1 }), &by)
        .unwrap();
    assert!(kept);
    assert!(matches!(
        wire,
        PaneContentWire::JsonSnapshot {
            interface: Some(_),
            ..
        }
    ));
    for pane in ["ghost", "repl"] {
        let (_, kept) = reg
            .store_agent_snapshot("cody-1", pane, json!({ "a": 1 }), &by)
            .unwrap();
        assert!(!kept, "{pane}");
    }
    let (_, kept) = reg
        .store_agent_snapshot("nobody", "notes", json!({ "a": 1 }), &by)
        .unwrap();
    assert!(!kept, "a focus with no layout");
    assert!(reg
        .store_agent_snapshot("cody-1", "notes", over_the_limit(), &by)
        .is_err());
}

// ── kept files ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_kept_snapshot_is_one_private_hash_named_file_beside_the_store() {
    let dir = TempDir::new().unwrap();
    let d = daemon(dir.path());
    d.seed("ledger-7");
    d.push("ledger-7", json!({ "a": 1 })).await;

    let file = d.file_of("ledger-7", "notes");
    assert_eq!(file.parent(), Some(content_dir(dir.path()).as_path()));
    let name = file.file_name().unwrap().to_str().unwrap().to_string();
    let stem = name.strip_suffix(".json").expect("a .json file");
    assert_eq!(stem.len(), 64, "{name}");
    assert!(
        stem.chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
        "lowercase hex: {name}"
    );
    assert!(
        !name.contains("ledger") && !name.contains("notes"),
        "{name}"
    );
    assert_eq!(
        kept_files(dir.path()),
        vec![file.clone()],
        "one file, no temp leftovers"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "mode is {mode:o}");
    }

    // A rewrite stays one private file with the same name.
    d.push("ledger-7", json!({ "a": 2 })).await;
    assert_eq!(kept_files(dir.path()), vec![file.clone()]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "after a rewrite: {mode:o}");
    }
}

#[tokio::test]
async fn each_pane_is_kept_in_its_own_file() {
    let dir = TempDir::new().unwrap();
    let d = daemon(dir.path());
    d.seed("cody-1");
    d.add_pane("cody-1", "other");
    d.seed("cody-2");
    for (tag, pane) in [
        ("cody-1", "notes"),
        ("cody-1", "other"),
        ("cody-2", "notes"),
    ] {
        let out = d
            .push_in(tag, pane, json!({ "who": format!("{tag}/{pane}") }))
            .await;
        assert_eq!(out["ok"], true, "{out}");
    }
    let files = kept_files(dir.path());
    assert_eq!(files.len(), 3, "{files:?}");
    for (tag, pane) in [
        ("cody-1", "notes"),
        ("cody-1", "other"),
        ("cody-2", "notes"),
    ] {
        assert!(files.contains(&d.file_of(tag, pane)), "{tag}/{pane}");
    }
}

/// A pushed record's file text, from a daemon that is then dropped.
async fn a_record_file(dir: &Path, tag: &str, pane: &str, value: Value) -> (PathBuf, String) {
    let d = daemon(dir);
    d.seed(tag);
    if pane != "notes" {
        d.add_pane(tag, pane);
    }
    d.push_in(tag, pane, value).await;
    let file = d.file_of(tag, pane);
    let text = std::fs::read_to_string(&file).unwrap();
    (file, text)
}

#[tokio::test]
async fn a_record_that_cannot_be_used_is_deleted_on_load_and_never_replayed() {
    let dir = TempDir::new().unwrap();
    let file = {
        let d = daemon(dir.path());
        d.seed("cody-1");
        d.add_pane("cody-1", "other");
        d.push("cody-1", json!({ "good": "record" })).await;
        d.push_in("cody-1", "other", json!({ "will": "be damaged" }))
            .await;
        d.file_of("cody-1", "other")
    };
    let good = daemon(dir.path()).file_of("cody-1", "notes");
    let original = std::fs::read_to_string(&file).unwrap();
    assert!(original.contains(r#""format":1"#), "set-up: {original}");

    for damaged in [
        // From a newer daemon: deleted on purpose (privacy over convenience).
        original.replace(r#""format":1"#, r#""format":2"#),
        "{ not json".to_string(),
        String::new(),
        // Valid JSON with the wrong shape; a parser's message would quote it.
        r#"{"format":1,"tag":"cody-1","pane_id":7,"secret":"do not log me"}"#.to_string(),
        // A record under another record's name.
        original.replace(r#""pane_id":"other""#, r#""pane_id":"elsewhere""#),
    ] {
        std::fs::write(&file, &damaged).unwrap();

        let after = daemon(dir.path());

        assert!(
            after.kept("cody-1", "other").is_none(),
            "{damaged:?}: loaded"
        );
        assert!(
            after.replayed().iter().all(|f| f["pane_id"] != "other"),
            "{damaged:?}: replayed"
        );
        assert!(!file.exists(), "{damaged:?}: still on disk");
        assert!(
            after.kept("cody-1", "notes").is_some() && good.exists(),
            "the good record still loads and stays"
        );
        // The pane is usable: a new push is kept again.
        after
            .push_in("cody-1", "other", json!({ "fresh": 1 }))
            .await;
        assert!(after.kept("cody-1", "other").is_some());
        assert!(file.exists());
    }
}

#[tokio::test]
async fn files_that_are_not_well_formed_record_names_are_deleted_on_load() {
    let dir = TempDir::new().unwrap();
    let d = daemon(dir.path());
    d.seed("cody-1");
    d.push("cody-1", json!({ "good": "record" })).await;
    let good = d.file_of("cody-1", "notes");
    let stem = good.file_name().unwrap().to_str().unwrap().to_string();
    let hash = stem.strip_suffix(".json").unwrap();
    let content = content_dir(dir.path());
    let strays = [
        // A crashed write's temp file, as the store names it.
        content.join(format!("{stem}.4242.tmp")),
        content.join("not-a-record.json"),
        content.join("notes.txt"),
        content.join(format!("{}.json", hash.to_uppercase())),
        content.join(format!("{}.json", &hash[..63])),
        content.join(".hidden"),
    ];
    for stray in &strays {
        std::fs::write(stray, r#"{"secret":"left behind"}"#).unwrap();
    }
    drop(d);

    let after = daemon(dir.path());

    for stray in &strays {
        assert!(!stray.exists(), "{stray:?} was left behind");
    }
    assert!(good.exists(), "the record is untouched");
    assert!(after.kept("cody-1", "notes").is_some());
    assert_eq!(kept_files(dir.path()), vec![good]);
}

#[tokio::test]
async fn a_record_that_loads_but_cannot_be_rebuilt_goes_when_its_pane_is_dropped() {
    let dir = TempDir::new().unwrap();
    let (file, text) = a_record_file(dir.path(), "cody-1", "notes", json!({ "a": 1 })).await;
    // A valid record whose value draws over the limit: skipped at load.
    let mut record: Value = serde_json::from_str(&text).unwrap();
    record["content"]["value"] = over_the_limit();
    std::fs::write(&file, serde_json::to_vec(&record).unwrap()).unwrap();

    let after = daemon(dir.path());

    assert!(after.kept("cody-1", "notes").is_none(), "not replayed");
    assert!(after.replayed().is_empty());
    assert!(file.exists(), "set-up: the skipped record is still on disk");

    after
        .panes
        .lock()
        .unwrap()
        .drop_agent_content("cody-1", "notes");

    assert!(
        !file.exists(),
        "its file went with the pane, though never in memory"
    );
}

#[tokio::test]
async fn dropping_a_focus_removes_the_files_of_records_that_were_never_loaded() {
    let dir = TempDir::new().unwrap();
    let (file, text) = a_record_file(dir.path(), "cody-1", "notes", json!({ "a": 1 })).await;
    let mut record: Value = serde_json::from_str(&text).unwrap();
    record["content"]["value"] = over_the_limit();
    std::fs::write(&file, serde_json::to_vec(&record).unwrap()).unwrap();
    let after = daemon(dir.path());
    assert!(after.kept("cody-1", "notes").is_none() && file.exists());

    after
        .panes
        .lock()
        .unwrap()
        .drop_agent_content_for_tag("cody-1");

    assert!(!file.exists());
}

#[tokio::test]
async fn dropping_a_pane_whose_file_is_already_missing_succeeds_quietly() {
    let dir = TempDir::new().unwrap();
    let d = daemon(dir.path());
    d.seed("cody-1");
    d.push("cody-1", json!({ "a": 1 })).await;
    let file = d.file_of("cody-1", "notes");
    std::fs::remove_file(&file).unwrap();

    d.panes
        .lock()
        .unwrap()
        .drop_agent_content("cody-1", "notes");
    // And a pane that never had content.
    d.panes
        .lock()
        .unwrap()
        .drop_agent_content("cody-1", "never");
    d.panes
        .lock()
        .unwrap()
        .drop_agent_content("nobody", "notes");

    assert!(d.kept("cody-1", "notes").is_none());
    assert!(!file.exists());
    // The pane takes content again afterwards.
    d.push("cody-1", json!({ "a": 2 })).await;
    assert!(file.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn a_delete_that_fails_is_retried_at_the_next_drop() {
    let dir = TempDir::new().unwrap();
    let d = daemon(dir.path());
    d.seed("cody-1");
    d.add_pane("cody-1", "other");
    d.push("cody-1", json!({ "a": 1 })).await;
    let file = d.file_of("cody-1", "notes");
    // Something deleting a file cannot remove: a directory of that name.
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    std::fs::write(file.join("inside"), "x").unwrap();

    d.panes
        .lock()
        .unwrap()
        .drop_agent_content("cody-1", "notes");
    assert!(file.is_dir(), "set-up: the delete failed");

    // The obstacle goes and a stale file takes its place; the next drop, of
    // any pane, retries the delete and removes it.
    std::fs::remove_dir_all(&file).unwrap();
    std::fs::write(&file, "stale content").unwrap();
    d.panes
        .lock()
        .unwrap()
        .drop_agent_content("cody-1", "other");

    assert!(!file.exists(), "the retry deleted it");
}

#[cfg(unix)]
#[tokio::test]
async fn the_content_directory_is_private_and_a_wider_one_is_narrowed() {
    use std::os::unix::fs::PermissionsExt;
    let mode_of = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let dir = TempDir::new().unwrap();
    let d = daemon(dir.path());
    d.seed("ledger-7");
    d.push("ledger-7", json!({ "a": 1 })).await;
    let content = content_dir(dir.path());
    assert_eq!(mode_of(&content), 0o700, "a new directory");
    assert_eq!(mode_of(&d.file_of("ledger-7", "notes")), 0o600);
    drop(d);

    // A directory an older daemon made with the default mode.
    std::fs::set_permissions(&content, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _ = daemon(dir.path());
    assert_eq!(mode_of(&content), 0o700, "narrowed at load");

    std::fs::set_permissions(&content, std::fs::Permissions::from_mode(0o775)).unwrap();
    let d = daemon(dir.path());
    d.push("ledger-7", json!({ "a": 2 })).await;
    assert_eq!(mode_of(&content), 0o700, "narrowed at a write");
    assert_eq!(mode_of(&d.file_of("ledger-7", "notes")), 0o600);
}

#[tokio::test]
async fn a_record_with_no_author_or_no_local_only_stamp_is_not_replayed_and_is_deleted() {
    let dir = TempDir::new().unwrap();
    let (no_author, no_local_only) = {
        let d = daemon(dir.path());
        d.seed("cody-1");
        d.add_pane("cody-1", "other");
        d.add_pane("cody-1", "third");
        d.push("cody-1", json!({ "ok": 1 })).await;
        d.push_in("cody-1", "other", json!({ "b": 2 })).await;
        d.push_in("cody-1", "third", json!({ "c": 3 })).await;
        (d.file_of("cody-1", "other"), d.file_of("cody-1", "third"))
    };
    let good = daemon(dir.path()).file_of("cody-1", "notes");
    let edit = |path: &Path, f: &dyn Fn(&mut Value)| {
        let mut record: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        f(&mut record);
        std::fs::write(path, serde_json::to_vec(&record).unwrap()).unwrap();
    };
    edit(&no_author, &|r| {
        r.as_object_mut().unwrap().remove("author");
    });
    edit(&no_local_only, &|r| {
        r["author"].as_object_mut().unwrap().remove("local_only");
    });

    let after = daemon(dir.path());

    for pane in ["other", "third"] {
        assert!(after.kept("cody-1", pane).is_none(), "{pane}: loaded");
    }
    let replayed = after.replayed();
    assert_eq!(replayed.len(), 1, "only the stamped record: {replayed:?}");
    assert_eq!(replayed[0]["pane_id"], "notes");
    assert!(
        !no_author.exists() && !no_local_only.exists(),
        "deleted at load"
    );
    assert!(good.exists());
}

#[tokio::test]
async fn a_record_whose_pane_is_no_longer_in_its_layout_is_deleted_on_load() {
    let dir = TempDir::new().unwrap();
    let (file, record) = {
        let d = daemon(dir.path());
        d.seed("cody-1");
        d.add_pane("cody-1", "other");
        d.push("cody-1", json!({ "a": 1 })).await;
        d.push_in("cody-1", "other", json!({ "b": 2 })).await;
        let file = d.file_of("cody-1", "other");
        let record = std::fs::read(&file).unwrap();
        // The pane goes (its file with it) ...
        d.panes
            .lock()
            .unwrap()
            .set_layout("cody-1", &side_by_side(&["notes"]))
            .unwrap();
        assert!(!file.exists(), "set-up: closing the pane deleted its file");
        (file, record)
    };
    // ... and a stale copy of the record is left behind (say, by a crash).
    std::fs::write(&file, &record).unwrap();

    let after = daemon(dir.path());

    assert!(after.kept("cody-1", "other").is_none());
    assert!(!file.exists(), "the stale record is deleted");
    assert!(
        after.kept("cody-1", "notes").is_some(),
        "its sibling is untouched"
    );
    assert_eq!(after.replayed().len(), 1);
}

#[tokio::test]
async fn a_record_for_a_focus_that_no_longer_exists_is_deleted_on_load() {
    let dir = TempDir::new().unwrap();
    let (file, record) = {
        let d = daemon(dir.path());
        d.seed("cody-1");
        d.push("cody-1", json!({ "a": 1 })).await;
        let file = d.file_of("cody-1", "notes");
        let record = std::fs::read(&file).unwrap();
        d.panes.lock().unwrap().remove_focus("cody-1");
        (file, record)
    };
    std::fs::write(&file, &record).unwrap();

    let after = daemon(dir.path());

    assert!(after.kept("cody-1", "notes").is_none());
    assert!(!file.exists());
}

// ── a reload ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn kept_snapshots_survive_a_reload_with_their_author_and_version() {
    let dir = TempDir::new().unwrap();
    let before = {
        let d = daemon(dir.path());
        d.seed("cody-1");
        d.add_pane("cody-1", "other");
        d.seed("secret-1");
        // An author whose focus is sensitive is stamped local only.
        let _hold = d.tags.hold_sensitive("secret-1");
        d.push("cody-1", json!({ "a": 1, "list": [1, 2] })).await;
        d.push_in("cody-1", "other", json!({ "b": "two" })).await;
        d.push("secret-1", json!({ "c": null })).await;
        d.replayed()
    };
    assert_eq!(before.len(), 3, "set-up: {before:?}");

    let after = daemon(dir.path());

    assert_eq!(
        after.replayed(),
        before,
        "the same frames, authors and versions"
    );
    let secret = after.kept("secret-1", "notes").expect("kept");
    assert_eq!(
        secret.author,
        PaneAuthor {
            tag: "secret-1".into(),
            local_only: true
        },
        "the local-only stamp came back, though nothing marks the focus sensitive now"
    );
    assert!(!after.tags.tag_is_sensitive("secret-1"), "set-up");
    assert_eq!(secret.value, json!({ "c": null }));
    assert_eq!(
        secret.interface,
        build_json_snapshot_interface("secret-1", "notes", &secret.value, secret.version).unwrap(),
        "the interface is rebuilt from the stored value"
    );
}

#[tokio::test]
async fn the_next_version_after_a_reload_is_higher_than_every_one_loaded() {
    let dir = TempDir::new().unwrap();
    let highest = {
        let d = daemon(dir.path());
        d.seed("cody-1");
        d.add_pane("cody-1", "other");
        let mut versions = Vec::new();
        for n in 0..4 {
            d.push("cody-1", json!({ "n": n })).await;
            versions.push(d.kept("cody-1", "notes").unwrap().version);
        }
        d.push_in("cody-1", "other", json!({ "o": 1 })).await;
        versions.push(d.kept("cody-1", "other").unwrap().version);
        d.push("cody-1", json!({ "n": 4 })).await;
        versions.push(d.kept("cody-1", "notes").unwrap().version);
        versions.into_iter().max().unwrap()
    };

    let mut after = daemon(dir.path());
    let loaded_max = after
        .panes
        .lock()
        .unwrap()
        .stored_agent_contents()
        .iter()
        .filter_map(|f| match f {
            ServerMsg::PaneContent {
                content:
                    PaneContentWire::JsonSnapshot {
                        interface: Some(i), ..
                    },
                ..
            } => Some(i.version),
            _ => None,
        })
        .max()
        .expect("loaded something");
    assert_eq!(loaded_max, highest, "set-up");

    after.push("cody-1", json!({ "n": 99 })).await;
    let next = after.the_frame().await.interface().version;
    assert!(next > loaded_max, "{next} should be above {loaded_max}");
    after.add_pane("cody-1", "third");
    let out = after.push_in("cody-1", "third", json!({ "t": 1 })).await;
    assert_eq!(out["ok"], true);
    let third = after.the_frame().await.interface().version;
    assert!(third > next);
}

#[tokio::test]
async fn pushing_the_same_value_again_after_a_reload_keeps_the_loaded_version() {
    let dir = TempDir::new().unwrap();
    let version = {
        let d = daemon(dir.path());
        d.seed("cody-1");
        d.push("cody-1", json!({ "a": 1 })).await;
        d.kept("cody-1", "notes").unwrap().version
    };

    let mut after = daemon(dir.path());
    after.push("cody-1", json!({ "a": 1 })).await;

    assert_eq!(after.the_frame().await.interface().version, version);
}

// ── what removes a kept snapshot ─────────────────────────────────────────────

/// `tag`'s `notes` pane is kept, then `act` runs; afterwards the snapshot is
/// gone from memory, from disk, from what a late attach is replayed, and from
/// what a reloaded daemon loads. Another focus's kept snapshot is untouched.
async fn assert_removes_the_kept_snapshot(
    tag: &str,
    pane: &str,
    prepare: impl Fn(&Daemon),
    act: impl Fn(&Daemon),
) {
    let dir = TempDir::new().unwrap();
    let mut d = daemon(dir.path());
    d.seed("bystander");
    d.push("bystander", json!({ "stays": true })).await;
    prepare(&d);
    let out = d.push_in(tag, pane, json!({ "a": 1 })).await;
    assert_eq!(out["ok"], true, "{out}");
    d.published().await;
    let file = d.file_of(tag, pane);
    assert!(
        d.kept(tag, pane).is_some() && file.exists(),
        "set-up: it is kept"
    );

    act(&d);

    assert!(d.kept(tag, pane).is_none(), "{tag}/{pane}: still in memory");
    assert!(!file.exists(), "{tag}/{pane}: still on disk");
    let replayed = d.replayed();
    assert_eq!(
        replayed.len(),
        1,
        "only the bystander's is replayed: {replayed:?}"
    );
    assert_eq!(replayed[0]["tag"], "bystander");
    assert_eq!(
        kept_files(dir.path()).len(),
        1,
        "{:?}",
        kept_files(dir.path())
    );
    assert!(d.kept("bystander", "notes").is_some());

    let after = daemon(dir.path());
    assert!(
        after.kept(tag, pane).is_none(),
        "{tag}/{pane}: back after a reload"
    );
    assert_eq!(after.replayed().len(), 1);
}

#[tokio::test]
async fn a_reset_removes_the_kept_snapshot() {
    assert_removes_the_kept_snapshot(
        "cody-1",
        "notes",
        |d| d.seed("cody-1"),
        |d| {
            d.panes.lock().unwrap().reset("cody-1").unwrap();
        },
    )
    .await;
}

#[tokio::test]
async fn a_reset_removes_a_snapshot_in_a_pane_the_default_layout_keeps() {
    // The `mother` focus's default layout has its own `mother_queue` pane: it
    // is still a pane after the reset, and still empty of agent content.
    assert_removes_the_kept_snapshot(
        "mother",
        "mother_queue",
        |d| {
            d.panes.lock().unwrap().init_focus("mother");
        },
        |d| {
            let tree = d.panes.lock().unwrap().reset("mother").unwrap();
            assert!(
                tree.pane_ids().contains(&"mother_queue".to_string()),
                "set-up: the pane survives the reset: {tree:?}"
            );
        },
    )
    .await;
}

#[tokio::test]
async fn removing_the_focus_removes_the_kept_snapshot() {
    assert_removes_the_kept_snapshot(
        "cody-1",
        "notes",
        |d| d.seed("cody-1"),
        |d| {
            assert!(d.panes.lock().unwrap().remove_focus("cody-1"));
        },
    )
    .await;
}

#[tokio::test]
async fn a_layout_that_drops_the_pane_removes_its_kept_snapshot_and_only_its() {
    let dir = TempDir::new().unwrap();
    let d = daemon(dir.path());
    d.seed("cody-1");
    d.add_pane("cody-1", "other");
    d.push("cody-1", json!({ "a": 1 })).await;
    let out = d.push_in("cody-1", "other", json!({ "b": 2 })).await;
    assert_eq!(out["ok"], true);
    let (notes_file, other_file) = (d.file_of("cody-1", "notes"), d.file_of("cody-1", "other"));

    d.panes
        .lock()
        .unwrap()
        .set_layout("cody-1", &side_by_side(&["notes"]))
        .unwrap();

    assert!(d.kept("cody-1", "other").is_none());
    assert!(!other_file.exists());
    assert!(
        d.kept("cody-1", "notes").is_some(),
        "the pane that stayed keeps its content"
    );
    assert!(notes_file.exists());
    assert_eq!(d.replayed().len(), 1);
    let after = daemon(dir.path());
    assert!(after.kept("cody-1", "other").is_none());
    assert!(after.kept("cody-1", "notes").is_some());
}

#[tokio::test]
async fn an_agents_own_layout_change_that_drops_the_pane_removes_its_kept_snapshot() {
    let dir = TempDir::new().unwrap();
    let d = daemon(dir.path());
    d.seed("cody-1");
    d.push("cody-1", json!({ "a": 1 })).await;
    let file = d.file_of("cody-1", "notes");

    let out = d
        .call(
            "cody-1",
            "nostromo.set_pane_layout",
            json!({ "view_id": "cody-1", "ratios": { "tree": PaneTree::leaf("repl") } }),
        )
        .await;
    assert_eq!(out["ok"], true, "{out}");

    assert!(d.kept("cody-1", "notes").is_none());
    assert!(!file.exists());
    assert!(d.replayed().is_empty());
}

#[tokio::test]
async fn closing_the_panes_tab_removes_its_kept_snapshot() {
    let dir = TempDir::new().unwrap();
    let d = daemon(dir.path());
    d.panes.lock().unwrap().init_focus("cody-1");
    let tabs = PaneTree::Tabs {
        children: ["detail.0", "detail.1"]
            .iter()
            .map(|id| PaneTree::Leaf {
                pane_id: (*id).into(),
            })
            .collect(),
        labels: vec!["one".into(), "two".into()],
        active: 0,
        region: Some("detail".into()),
    };
    let tree = PaneTree::Split {
        direction: SplitDirection::Vertical,
        children: vec![
            tabs,
            PaneTree::Leaf {
                pane_id: "repl".into(),
            },
        ],
        ratios: vec![0.6, 0.4],
    };
    d.panes
        .lock()
        .unwrap()
        .set_layout("cody-1", &json!({ "tree": tree }))
        .unwrap();
    for pane in ["detail.0", "detail.1"] {
        let out = d.push_in("cody-1", pane, json!({ "pane": pane })).await;
        assert_eq!(out["ok"], true, "{out}");
    }
    let closed_file = d.file_of("cody-1", "detail.1");

    d.panes
        .lock()
        .unwrap()
        .close_tab("cody-1", "detail.1")
        .unwrap();

    assert!(d.kept("cody-1", "detail.1").is_none());
    assert!(!closed_file.exists());
    assert!(
        d.kept("cody-1", "detail.0").is_some(),
        "the sibling tab stays"
    );
    let after = daemon(dir.path());
    assert!(after.kept("cody-1", "detail.1").is_none());
    assert!(after.kept("cody-1", "detail.0").is_some());
}

#[tokio::test]
async fn binding_the_pane_to_a_source_removes_its_kept_snapshot() {
    assert_removes_the_kept_snapshot(
        "cody-1",
        "notes",
        |d| d.seed("cody-1"),
        |d| {
            d.panes
                .lock()
                .unwrap()
                .bind_source("cody-1", "notes", QUEUE_SOURCE);
        },
    )
    .await;
}

#[tokio::test]
async fn a_bound_pane_does_not_get_its_old_snapshot_back_after_a_reload() {
    let dir = TempDir::new().unwrap();
    {
        let d = daemon(dir.path());
        d.seed("cody-1");
        d.push("cody-1", json!({ "a": 1 })).await;
        d.panes.lock().unwrap().bind_source_authored(
            "cody-1",
            "notes",
            QUEUE_SOURCE,
            None,
            Some(ordinary("perri")),
        );
    }

    let after = daemon(dir.path());

    assert!(after.kept("cody-1", "notes").is_none());
    assert_eq!(
        after.panes.lock().unwrap().source_for("cody-1", "notes"),
        Some(QUEUE_SOURCE),
        "the binding itself survives"
    );
    assert!(after.replayed().is_empty());
}

#[tokio::test]
async fn a_focus_that_reuses_a_removed_focus_tag_starts_without_its_snapshots() {
    let dir = TempDir::new().unwrap();
    let d = daemon(dir.path());
    d.seed("cody-core-1");
    d.push("cody-core-1", json!({ "old": "focus" })).await;
    assert!(d.panes.lock().unwrap().remove_focus("cody-core-1"));

    d.seed("cody-core-1");

    assert!(d.kept("cody-core-1", "notes").is_none());
    assert!(d.replayed().is_empty());
}
