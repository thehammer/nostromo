//! Agents change panes in their OWN focus only, from outside the daemon.
//!
//! What these pin, through the real tool dispatch of a daemon-hosted
//! `McpSharedState` (no socket is needed: `dispatch` is what a socket call
//! reaches):
//!
//! * every tool that changes what a focus shows, or how it is laid out, works
//!   for a session aimed at its own focus (`set_pane_content`,
//!   `set_pane_layout`, `create_pane`, `reset_panes`, `apply_layout`,
//!   `refresh_pane_content`, `show`, `ask_decision`);
//! * aimed at another focus it is refused with `not_your_focus`, and nothing
//!   happened: no frame was broadcast, the pane tree and the source bindings are
//!   as they were, nothing was marked painted;
//! * a caller the daemon cannot place is refused with `unidentified_caller`,
//!   whatever the configuration says and even when a `view_id` is given;
//! * the operator's `[qa] allow_cross_focus_pane_writes` lifts the refusal
//!   (except for `ask_decision`), each such write is logged at INFO (tool and
//!   tags, never content), and nothing a session, an environment variable or a
//!   network peer can reach sets it;
//! * the author's audience (sensitive, PHI-scoped, work-egress) is stamped on
//!   every frame at send time from the AUTHOR's focus;
//! * Perri's and the coordinator's tools keep working across focuses, never
//!   refused, and name their caller as the author of what they cause to be shown;
//! * reading tools stay open and never return another focus's pane content;
//! * the agent-facing text and docs say all of it.
//!
//! Who may SEE a frame (paired devices, TCP peers, the uplink, replays) is in
//! `tests/pane_author_audience.rs`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use nostromo::config::Config;
use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::pane_registry::{PaneRegistry, SplitPosition};
use nostromo::ipc::protocol::{PaneAuthor, PaneContentWire, ServerMsg};
use nostromo::ipc::uplink::PhiScope;
use nostromo::ipc::SessionManager;
use nostromo::mcp::tools::{dispatch, tool_descriptors, ToolResult};
use nostromo::mcp::{DaemonMcpBackend, McpSharedState, PaneWritePolicy, PerriDaemonState};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::{broadcast, watch};

/// Free text an agent hands a tool. It must never reach a log line.
const MARKER: &str = "OWNFOCUS-MARKER-7731-do-not-log";

const NOT_YOUR_FOCUS_DETAIL: &str = "a session may only change panes in its own focus";

// ── process-wide set-up ───────────────────────────────────────────────────────

/// `nostromo.show` and every dispatch read `~/.nostromo` (views config, tool
/// policy) fresh on each call. Point `$HOME` at an empty directory, once per
/// process, so no test reads or writes the operator's.
fn isolate_home() {
    static HOME: OnceLock<TempDir> = OnceLock::new();
    HOME.get_or_init(|| {
        let dir = TempDir::new().expect("tempdir for $HOME");
        std::fs::create_dir_all(dir.path().join(".nostromo")).unwrap();
        std::env::set_var("HOME", dir.path());
        dir
    });
}

static LOGS: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();

#[derive(Clone)]
struct Sink(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Sink {
    type Writer = Sink;
    fn make_writer(&'a self) -> Sink {
        self.clone()
    }
}

/// Capture every INFO-and-above `tracing` event of this process, once.
fn install_log_capture() {
    LOGS.get_or_init(|| {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .without_time()
            .with_writer(Sink(Arc::clone(&buf)))
            .finish();
        let _ = tracing::subscriber::set_global_default(subscriber);
        buf
    });
}

fn all_logs() -> String {
    let buf = LOGS.get().expect("install_log_capture ran");
    String::from_utf8_lossy(&buf.lock().unwrap()).into_owned()
}

/// The log lines of `level` ("INFO" / "WARN") that mention every needle.
fn log_lines(level: &str, needles: &[&str]) -> Vec<String> {
    all_logs()
        .lines()
        .filter(|l| l.trim_start().starts_with(level))
        .filter(|l| needles.iter().all(|n| l.contains(n)))
        .map(str::to_string)
        .collect()
}

// ── the daemon under test ─────────────────────────────────────────────────────

struct World {
    state: McpSharedState,
    /// Everything the daemon broadcasts, read by the test.
    rx: broadcast::Receiver<ServerMsg>,
    tx: broadcast::Sender<ServerMsg>,
    panes: Arc<Mutex<PaneRegistry>>,
    sessions: Arc<Mutex<SessionManager>>,
    decisions: Arc<Mutex<DecisionRegistry>>,
    _queue_tx: watch::Sender<Option<nostromo::data::perri_queue::PrQueueSnapshot>>,
    _dir: TempDir,
}

/// A daemon with the default (safe) policy.
fn world() -> World {
    world_with(PaneWritePolicy::default())
}

/// A daemon whose operator turned the QA switch on.
fn world_qa() -> World {
    world_with(PaneWritePolicy {
        allow_cross_focus: true,
        ..Default::default()
    })
}

fn world_with(policy: PaneWritePolicy) -> World {
    isolate_home();
    install_log_capture();
    let dir = TempDir::new().unwrap();
    let panes = Arc::new(Mutex::new(PaneRegistry::with_store_path(
        dir.path().join("panes.json"),
    )));
    let sessions = Arc::new(Mutex::new(SessionManager::with_store_path(
        dir.path().join("sessions.json"),
    )));
    let decisions = Arc::new(Mutex::new(DecisionRegistry::default()));
    // A modal needs somebody to answer it.
    decisions.lock().unwrap().add_operator("operator-conn");
    let (tx, rx) = broadcast::channel(512);
    let perri_state_dir = dir.path().join("perri-state");
    let backend = DaemonMcpBackend {
        pane_registry: Arc::clone(&panes),
        session_mgr: Arc::clone(&sessions),
        broadcast_tx: tx.clone(),
        perri: PerriDaemonState {
            state_dir: Some(perri_state_dir),
            settle_timeout: Duration::from_millis(100),
            ..Default::default()
        },
        decisions: Arc::clone(&decisions),
        tickets: Default::default(),
        tracker: Default::default(),
        terminals: nostromo::terminal::TerminalAgentApi::in_memory(),
        pane_policy: policy,
        visuals: Default::default(),
    };
    let mut state = McpSharedState::for_daemon(backend);
    // A source that needs no network: a seeded PR queue.
    let snapshot: nostromo::data::perri_queue::PrQueueSnapshot = serde_json::from_value(json!({
        "generated_at": null,
        "items": [{ "repo": "acme/web", "number": 42, "title": "Add widget", "author": "alice",
                    "bucket": "requested", "ci_state": "success", "url": "https://example.com/42" }],
        "stale": false,
        "error": null,
    }))
    .unwrap();
    let (queue_tx, queue_rx) = watch::channel(Some(snapshot));
    state.perri_queue_rx = queue_rx;
    World {
        state,
        rx,
        tx,
        panes,
        sessions,
        decisions,
        _queue_tx: queue_tx,
        _dir: dir,
    }
}

impl World {
    /// Give `tag` a tree with a `notes` pane beside the REPL, the `notes` pane
    /// bound to a source: something every refused write would visibly change.
    fn seed(&self, tag: &str) {
        let mut reg = self.panes.lock().unwrap();
        reg.init_focus(tag);
        reg.create_pane(tag, "notes", SplitPosition::Right, "repl")
            .unwrap();
        reg.bind_source(tag, "notes", "perri.get_current_pr");
    }

    /// Everything observable about one focus's panes.
    fn snapshot(&self, tag: &str) -> Value {
        let reg = self.panes.lock().unwrap();
        let painted: Vec<(String, bool)> = reg
            .pane_ids(tag)
            .into_iter()
            .map(|p| {
                let painted = reg.has_been_painted(tag, &p);
                (p, painted)
            })
            .collect();
        json!({
            "exists": reg.contains(tag),
            "tree": reg.get(tag).map(|t| serde_json::to_value(t).unwrap()),
            "bindings": reg
                .all_bindings()
                .into_iter()
                .filter(|(t, _, _)| t == tag)
                .map(|(_, pane, b)| json!([pane, b.source, b.params]))
                .collect::<Vec<_>>(),
            "painted": painted,
        })
    }

    fn mark_sensitive(&self, tag: &str) {
        self.sessions.lock().unwrap().sensitive_tags().mark_tag(tag);
    }

    /// Everything broadcast since the last call.
    fn frames(&mut self) -> Vec<ServerMsg> {
        let mut out = Vec::new();
        while let Ok(m) = self.rx.try_recv() {
            out.push(m);
        }
        out
    }

    fn nothing_was_broadcast(&mut self) -> bool {
        matches!(
            self.rx.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        )
    }

    fn source_for(&self, tag: &str, pane: &str) -> Option<String> {
        self.panes
            .lock()
            .unwrap()
            .source_for(tag, pane)
            .map(str::to_string)
    }

    fn pane_ids(&self, tag: &str) -> Vec<String> {
        self.panes.lock().unwrap().pane_ids(tag)
    }
}

async fn call(state: &McpSharedState, tool: &str, args: Value, caller: Option<&str>) -> Value {
    match dispatch(tool, Some(&args), state, caller).await {
        ToolResult::Ok(content) => {
            let text = content[0]["text"].as_str().expect("a text content");
            serde_json::from_str(text).expect("the tool answers JSON")
        }
        ToolResult::UnknownTool(n) => panic!("unknown tool {n}"),
        ToolResult::Forbidden(n) => panic!("forbidden tool {n}"),
        _ => panic!("{tool} was refused by the dispatcher"),
    }
}

fn not_your_focus() -> Value {
    json!({ "error": "not_your_focus", "detail": NOT_YOUR_FOCUS_DETAIL })
}

fn pane_content_frames(
    frames: &[ServerMsg],
) -> Vec<(&str, &str, &PaneContentWire, Option<&PaneAuthor>)> {
    frames
        .iter()
        .filter_map(|m| match m {
            ServerMsg::PaneContent {
                tag,
                pane_id,
                content,
                author,
                ..
            } => Some((tag.as_str(), pane_id.as_str(), content, author.as_ref())),
            _ => None,
        })
        .collect()
}

fn layout_frame_for(frames: &[ServerMsg], tag: &str) -> bool {
    frames
        .iter()
        .any(|m| matches!(m, ServerMsg::FocusLayout { tag: t, .. } if t == tag))
}

// ── the gated tools ───────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug)]
enum Gated {
    SetPaneContent,
    SetPaneLayout,
    CreatePane,
    ResetPanes,
    ApplyLayoutInline,
    ApplyLayoutNamed,
    RefreshPane,
    Show,
    AskDecision,
}

impl Gated {
    fn tool(self) -> &'static str {
        match self {
            Gated::SetPaneContent => "nostromo.set_pane_content",
            Gated::SetPaneLayout => "nostromo.set_pane_layout",
            Gated::CreatePane => "nostromo.create_pane",
            Gated::ResetPanes => "nostromo.reset_panes",
            Gated::ApplyLayoutInline | Gated::ApplyLayoutNamed => "nostromo.apply_layout",
            Gated::RefreshPane => "nostromo.refresh_pane_content",
            Gated::Show => "nostromo.show",
            Gated::AskDecision => "nostromo.ask_decision",
        }
    }

    /// Arguments aiming the tool at `target` (a focus `World::seed` prepared).
    fn args(self, target: &str) -> Value {
        match self {
            Gated::SetPaneContent => json!({
                "view_id": target, "pane_id": "notes",
                "content": { "type": "text", "text": MARKER },
            }),
            Gated::SetPaneLayout => json!({
                "view_id": target, "ratios": { "notes": 0.8, "repl": 0.2 },
            }),
            Gated::CreatePane => json!({
                "view_id": target, "pane_id": "scratch",
                "position": "split_right", "relative_to": "repl",
            }),
            Gated::ResetPanes => json!({ "view_id": target }),
            Gated::ApplyLayoutInline => json!({
                "view_id": target,
                "tree": {
                    "direction": "horizontal", "ratios": [0.5, 0.5],
                    "children": [{ "pane": "notes" }, { "pane": "repl" }],
                },
                "panes": { "notes": {
                    "source": "perri.list_pr_queue", "content_kind": "pr_list",
                    "placeholder": MARKER,
                } },
            }),
            Gated::ApplyLayoutNamed => json!({ "view_id": target, "name": "perri-standard" }),
            Gated::RefreshPane => json!({
                "view_id": target, "pane_id": "notes",
                "source": "perri.list_pr_queue", "placeholder": MARKER,
            }),
            Gated::Show => json!({ "view_id": target, "type": "review_queue" }),
            Gated::AskDecision => json!({
                "view_id": target, "prompt": MARKER, "timeout_secs": 1,
                "choices": [{ "id": "yes", "label": "Yes" }, { "id": "no", "label": "No" }],
            }),
        }
    }

    /// Did the tool's effect land on `target`? `frames` is what it broadcast.
    fn landed(self, w: &World, target: &str, frames: &[ServerMsg]) -> bool {
        let content = pane_content_frames(frames)
            .into_iter()
            .filter(|(t, ..)| *t == target)
            .collect::<Vec<_>>();
        match self {
            Gated::SetPaneContent => {
                w.source_for(target, "notes").is_none()
                    && content.iter().any(|(_, p, c, _)| {
                        *p == "notes"
                            && matches!(c, PaneContentWire::Text { text } if text == MARKER)
                    })
            }
            Gated::SetPaneLayout | Gated::ApplyLayoutNamed => layout_frame_for(frames, target),
            Gated::CreatePane => w.pane_ids(target).contains(&"scratch".to_string()),
            Gated::ResetPanes => w.pane_ids(target) == vec!["repl".to_string()],
            Gated::ApplyLayoutInline | Gated::RefreshPane => {
                w.source_for(target, "notes").as_deref() == Some("perri.list_pr_queue")
                    && content.iter().any(|(_, p, ..)| *p == "notes")
            }
            Gated::Show => {
                layout_frame_for(frames, target)
                    && w.source_for(target, "queue").as_deref() == Some("perri.list_pr_queue")
                    && content.iter().any(|(_, p, ..)| *p == "queue")
            }
            Gated::AskDecision => frames
                .iter()
                .any(|m| matches!(m, ServerMsg::DecisionRequest { tag, .. } if tag == target)),
        }
    }
}

/// Call `tool` as `caller`. A decision blocks until answered, so the operator
/// answers any modal that is raised.
async fn invoke(w: &World, tool: Gated, caller: Option<&str>, target: &str) -> Value {
    let args = tool.args(target);
    if !matches!(tool, Gated::AskDecision) {
        return call(&w.state, tool.tool(), args, caller).await;
    }
    let mut modal_rx = w.tx.subscribe();
    let state = w.state.clone();
    let caller = caller.map(str::to_string);
    let name = tool.tool();
    let mut task = tokio::spawn(async move { call(&state, name, args, caller.as_deref()).await });
    loop {
        tokio::select! {
            done = &mut task => return done.expect("the call ran"),
            msg = modal_rx.recv() => {
                if let Ok(ServerMsg::DecisionRequest { request_id, .. }) = msg {
                    w.decisions.lock().unwrap().answer(&request_id, Some("yes".into()));
                }
            }
        }
    }
}

/// The contract of one gated tool, as tests named after the behaviour.
macro_rules! gated_tool {
    ($module:ident, $tool:expr, $flag:ident) => {
        mod $module {
            use super::*;

            const TOOL: Gated = $tool;

            /// Tags unique to the module and the case, so a log line found for one
            /// test can only have been written by it (one process may run several).
            fn tags(case: &str) -> (String, String) {
                let base = stringify!($module).replace('_', "-");
                (format!("{base}-{case}-author"), format!("{base}-{case}-target"))
            }

            #[tokio::test]
            async fn a_session_can_use_it_in_its_own_focus() {
                let mut w = world();
                let (me, _) = tags("own");
                w.seed(&me);
                let _ = w.frames();
                let out = invoke(&w, TOOL, Some(&me), &me).await;
                assert!(out.get("error").is_none(), "{out}");
                let frames = w.frames();
                assert!(TOOL.landed(&w, &me, &frames), "no effect on its own focus: {frames:?}");
            }

            #[tokio::test]
            async fn aimed_at_another_focus_it_is_refused_with_not_your_focus_and_changes_nothing() {
                let mut w = world();
                let (me, other) = tags("refused");
                w.seed(&me);
                w.seed(&other);
                let _ = w.frames();
                let before = (w.snapshot(&other), w.snapshot(&me));

                let out = invoke(&w, TOOL, Some(&me), &other).await;

                assert_eq!(out, not_your_focus());
                assert!(w.nothing_was_broadcast(), "a refused write broadcast a frame");
                assert_eq!(w.snapshot(&other), before.0, "the other focus changed");
                assert_eq!(w.snapshot(&me), before.1, "the caller's own focus changed");
                assert_eq!(
                    w.source_for(&other, "notes").as_deref(),
                    Some("perri.get_current_pr"),
                    "the other focus's source binding was touched"
                );
                // The refusal is logged with who and where, never what.
                let warns = log_lines("WARN", &[TOOL.tool(), &me, &other]);
                assert_eq!(warns.len(), 1, "one WARN naming tool, author and target: {warns:?}");
                assert!(!all_logs().contains(MARKER), "content reached the logs");
            }

            #[tokio::test]
            async fn a_caller_the_daemon_cannot_place_is_refused_with_unidentified_caller_flag_or_no_flag() {
                for qa in [false, true] {
                    let mut w = if qa { world_qa() } else { world() };
                    let (_, target) = tags(if qa { "unplaced-qa" } else { "unplaced" });
                    w.seed(&target);
                    let _ = w.frames();
                    let before = w.snapshot(&target);
                    for caller in [None, Some("")] {
                        // A `view_id` is given: naming a focus does not identify a caller.
                        let out = invoke(&w, TOOL, caller, &target).await;
                        assert_eq!(
                            out,
                            json!({ "error": "unidentified_caller" }),
                            "caller {caller:?}, qa flag {qa}"
                        );
                        assert!(w.nothing_was_broadcast(), "caller {caller:?}, qa flag {qa}");
                        assert_eq!(w.snapshot(&target), before, "caller {caller:?}, qa flag {qa}");
                    }
                }
            }

            gated_tool!(@flag $flag);
        }
    };
    (@flag extends) => {
        #[tokio::test]
        async fn with_the_qa_flag_on_another_focus_is_accepted_and_each_write_is_logged_without_content() {
            let mut w = world_qa();
            let (me, other) = tags("qa");
            w.seed(&me);
            w.seed(&other);
            let _ = w.frames();
            let mine_before = w.snapshot(&me);

            let out = invoke(&w, TOOL, Some(&me), &other).await;

            assert!(out.get("error").is_none(), "{out}");
            let frames = w.frames();
            assert!(TOOL.landed(&w, &other, &frames), "no effect on the target: {frames:?}");
            assert_eq!(w.snapshot(&me), mine_before, "the caller's own focus changed");

            let infos = log_lines("INFO", &[TOOL.tool(), &me, &other]);
            assert_eq!(infos.len(), 1, "exactly one INFO naming tool, author and target: {infos:?}");
            assert!(
                log_lines("WARN", &[TOOL.tool(), &me, &other]).is_empty(),
                "an allowed write is not a refusal"
            );
            assert!(!all_logs().contains(MARKER), "content reached the logs");
        }
    };
    (@flag never) => {
        #[tokio::test]
        async fn even_with_the_qa_flag_on_another_focus_is_refused_and_no_modal_is_raised() {
            let mut w = world_qa();
            let (me, other) = tags("qa");
            w.seed(&me);
            w.seed(&other);
            let _ = w.frames();

            let out = invoke(&w, TOOL, Some(&me), &other).await;

            assert_eq!(out, not_your_focus());
            assert!(w.nothing_was_broadcast(), "a modal reached the operator");
            assert!(
                log_lines("INFO", &[TOOL.tool(), &me, &other]).is_empty(),
                "a refusal is not logged as an allowed write"
            );
        }
    };
}

gated_tool!(set_pane_content, Gated::SetPaneContent, extends);
gated_tool!(set_pane_layout, Gated::SetPaneLayout, extends);
gated_tool!(create_pane, Gated::CreatePane, extends);
gated_tool!(reset_panes, Gated::ResetPanes, extends);
gated_tool!(apply_layout_inline, Gated::ApplyLayoutInline, extends);
gated_tool!(apply_layout_named, Gated::ApplyLayoutNamed, extends);
gated_tool!(refresh_pane_content, Gated::RefreshPane, extends);
gated_tool!(show, Gated::Show, extends);
gated_tool!(ask_decision, Gated::AskDecision, never);

// ── the flag: default off, and only the operator's config file turns it on ────

#[test]
fn the_qa_flag_is_off_by_default_everywhere_it_has_a_default() {
    assert!(!PaneWritePolicy::default().allow_cross_focus);
    assert!(!Config::default().qa.allow_cross_focus_pane_writes);
    let w = world();
    assert!(
        !w.state
            .daemon
            .as_ref()
            .unwrap()
            .pane_policy
            .allow_cross_focus
    );
}

#[test]
fn the_config_file_turns_the_flag_on_under_qa_and_nowhere_else() {
    let on: Config = toml::from_str("[qa]\nallow_cross_focus_pane_writes = true\n").unwrap();
    assert!(on.qa.allow_cross_focus_pane_writes);

    for absent in [
        "",
        "[qa]\n",
        "[qa]\nallow_cross_focus_pane_writes = false\n",
    ] {
        let cfg: Config = toml::from_str(absent).unwrap();
        assert!(!cfg.qa.allow_cross_focus_pane_writes, "{absent:?}");
    }
    // The key outside `[qa]` is not the switch.
    let stray = toml::from_str::<Config>("allow_cross_focus_pane_writes = true\n");
    assert!(
        !stray.is_ok_and(|c| c.qa.allow_cross_focus_pane_writes),
        "the key counts only inside [qa]"
    );
}

#[test]
fn no_tool_descriptor_offers_the_flag() {
    for descriptor in tool_descriptors() {
        let text = descriptor.to_string();
        for needle in ["allow_cross_focus", "[qa]", "cross_focus"] {
            assert!(
                !text.contains(needle),
                "{} mentions {needle}",
                descriptor["name"]
            );
        }
    }
}

#[tokio::test]
async fn a_session_cannot_turn_the_flag_on_by_passing_it_to_a_tool() {
    let mut w = world();
    w.seed("flagger-a");
    w.seed("flagger-b");
    let _ = w.frames();
    for key in [
        "allow_cross_focus_pane_writes",
        "allow_cross_focus",
        "qa",
        "pane_policy",
    ] {
        let mut args = Gated::SetPaneContent.args("flagger-b");
        args[key] = if key == "qa" {
            json!({ "allow_cross_focus_pane_writes": true })
        } else {
            json!(true)
        };
        let out = call(
            &w.state,
            "nostromo.set_pane_content",
            args,
            Some("flagger-a"),
        )
        .await;
        assert_eq!(out, not_your_focus(), "{key}");
    }
    assert!(w.nothing_was_broadcast());
    assert!(
        !w.state
            .daemon
            .as_ref()
            .unwrap()
            .pane_policy
            .allow_cross_focus
    );
}

#[tokio::test]
async fn environment_variables_do_not_turn_the_flag_on() {
    for name in [
        "NOSTROMO_QA_DAEMON",
        "NOSTROMD_ALLOW_CROSS_FOCUS_PANE_WRITES",
        "NOSTROMO_ALLOW_CROSS_FOCUS_PANE_WRITES",
        "ALLOW_CROSS_FOCUS_PANE_WRITES",
        "NOSTROMO_QA_ALLOW_CROSS_FOCUS_PANE_WRITES",
    ] {
        std::env::set_var(name, "1");
    }
    assert!(!PaneWritePolicy::default().allow_cross_focus);
    assert!(!Config::default().qa.allow_cross_focus_pane_writes);
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("config.toml");
    std::fs::write(&file, "").unwrap();
    let loaded = Config::load(Some(file.as_path())).expect("an empty config loads");
    assert!(!loaded.qa.allow_cross_focus_pane_writes);

    let mut w = world();
    assert!(
        !w.state
            .daemon
            .as_ref()
            .unwrap()
            .pane_policy
            .allow_cross_focus
    );
    w.seed("env-a");
    w.seed("env-b");
    let _ = w.frames();
    let out = invoke(&w, Gated::SetPaneContent, Some("env-a"), "env-b").await;
    assert_eq!(out, not_your_focus());
    assert!(w.nothing_was_broadcast());
}

// ── the source scan: the flag has one reader, the daemon's startup ───────────

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Every `src/**/*.rs` as (path relative to `src/`, non-test code): comment
/// lines and `#[cfg(test)] mod ... { }` blocks removed.
fn non_test_sources() -> Vec<(String, String)> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    files.sort();
    files
        .into_iter()
        .map(|path| {
            let rel = path
                .strip_prefix(&src)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let text = std::fs::read_to_string(&path).unwrap();
            (rel, strip_tests_and_comments(&text))
        })
        .collect()
}

fn strip_tests_and_comments(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut kept = String::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.trim() == "#[cfg(test)]" && line == line.trim_start() {
            let next = lines.get(i + 1).copied().unwrap_or("");
            if next.starts_with("mod ") || next.starts_with("pub mod ") {
                if next.trim_end().ends_with(';') {
                    i += 2;
                } else {
                    // A module closes with a lone `}` in column 0.
                    i += 2;
                    while i < lines.len() && lines[i] != "}" {
                        i += 1;
                    }
                    i += 1;
                }
                continue;
            }
        }
        if !line.trim_start().starts_with("//") {
            kept.push_str(line);
            kept.push('\n');
        }
        i += 1;
    }
    kept
}

fn files_containing<'a>(sources: &'a [(String, String)], needle: &str) -> Vec<&'a str> {
    sources
        .iter()
        .filter(|(_, code)| code.contains(needle))
        .map(|(rel, _)| rel.as_str())
        .collect()
}

#[test]
fn the_scan_sees_the_daemons_source() {
    let sources = non_test_sources();
    assert!(sources.len() > 50, "only {} files scanned", sources.len());
    assert!(files_containing(&sources, "allow_cross_focus_pane_writes").contains(&"config.rs"));
    assert_eq!(
        strip_tests_and_comments(
            "// x\nfn a() {}\n#[cfg(test)]\nmod tests {\n    fn t() {}\n}\nfn b() {}\n"
        ),
        "fn a() {}\nfn b() {}\n"
    );
}

#[test]
fn only_the_daemons_startup_reads_the_flag_from_the_config() {
    let sources = non_test_sources();
    let mut readers: Vec<&str> = sources
        .iter()
        .filter(|(_, code)| code.contains(".allow_cross_focus_pane_writes"))
        .map(|(rel, _)| rel.as_str())
        .collect();
    readers.sort();
    assert_eq!(
        readers,
        vec!["bin/nostromd.rs"],
        "the flag is read from the config file by the daemon's startup, nowhere else"
    );
    assert!(
        files_containing(&sources, "CROSS_FOCUS").is_empty(),
        "no environment variable carries the flag"
    );
}

#[test]
fn the_pane_policy_is_only_ever_set_from_the_daemons_startup() {
    let sources = non_test_sources();
    let squashed: Vec<(&str, String)> = sources
        .iter()
        .map(|(rel, code)| {
            (
                rel.as_str(),
                code.chars().filter(|c| !c.is_whitespace()).collect(),
            )
        })
        .collect();
    // `pane_policy:` fills the field of a backend. The daemon's startup fills
    // it from the config; the field's own definition is in `mcp/state.rs`;
    // every other filler (test builders, the eval binary) takes the default,
    // which is the safe policy.
    for (rel, code) in &squashed {
        if matches!(*rel, "bin/nostromd.rs" | "mcp/state.rs") {
            continue;
        }
        for (at, _) in code.match_indices("pane_policy:") {
            let after = &code[at + "pane_policy:".len()..];
            assert!(
                after.starts_with("Default::default()")
                    || after.starts_with("PaneWritePolicy::default()"),
                "{rel} sets a pane policy that is not the default"
            );
        }
    }
    // `allow_cross_focus:` sets the flag in a literal: the startup (and the
    // field's definition).
    let mut sets: Vec<&str> = squashed
        .iter()
        .filter(|(_, code)| code.contains("allow_cross_focus:"))
        .map(|(rel, _)| *rel)
        .collect();
    sets.sort();
    assert_eq!(sets, vec!["bin/nostromd.rs", "mcp/state.rs"]);
    // And nothing but the startup's own `let` assigns either.
    for (rel, code) in squashed.iter().filter(|(rel, _)| *rel != "bin/nostromd.rs") {
        for needle in [
            "pane_policy=",
            ".allow_cross_focus=",
            "allow_cross_focus=true",
        ] {
            assert!(
                !code.contains(needle),
                "{rel} assigns the pane policy ({needle})"
            );
        }
    }
}

// ── the author stamp: decided at send time from the AUTHOR's focus ───────────

fn meta(tag: &str, path: &str) -> nostromo::ipc::protocol::FocusMeta {
    serde_json::from_value(json!({
        "tag": tag, "display_name": tag, "agent_name": "cody",
        "is_built_in": false, "project_path": path,
    }))
    .unwrap()
}

/// The author stamped on the one `PaneContent` a `set_pane_content` of `caller`
/// into `target` broadcast.
async fn stamp_of(w: &mut World, caller: &str, target: &str) -> Option<PaneAuthor> {
    let _ = w.frames();
    let out = call(
        &w.state,
        "nostromo.set_pane_content",
        json!({
            "view_id": target, "pane_id": "notes",
            "content": { "type": "text", "text": "stamped" },
            // An agent cannot name its own audience.
            "author": { "tag": "someone-else", "local_only": false },
        }),
        Some(caller),
    )
    .await;
    assert!(out.get("error").is_none(), "{out}");
    let frames = w.frames();
    let found = pane_content_frames(&frames);
    assert_eq!(found.len(), 1, "{frames:?}");
    found[0].3.cloned()
}

#[tokio::test]
async fn an_ordinary_authors_content_is_stamped_with_its_tag_and_not_local_only() {
    let mut w = world();
    w.seed("stamp-ord");
    assert_eq!(
        stamp_of(&mut w, "stamp-ord", "stamp-ord").await,
        Some(PaneAuthor {
            tag: "stamp-ord".into(),
            local_only: false
        })
    );
}

#[tokio::test]
async fn a_sensitive_authors_content_is_stamped_local_only_whatever_focus_it_lands_in() {
    let mut w = world_qa();
    w.seed("stamp-sens");
    w.seed("stamp-into");
    w.mark_sensitive("stamp-sens");
    for target in ["stamp-sens", "stamp-into"] {
        assert_eq!(
            stamp_of(&mut w, "stamp-sens", target).await,
            Some(PaneAuthor {
                tag: "stamp-sens".into(),
                local_only: true
            }),
            "into {target}"
        );
    }
}

#[tokio::test]
async fn the_stamp_follows_the_author_not_the_target_focus() {
    // An ordinary author writing into a sensitive focus is not itself local
    // only: that focus's own classification covers the content.
    let mut w = world_qa();
    w.seed("stamp-plain");
    w.seed("stamp-secret");
    w.mark_sensitive("stamp-secret");
    assert_eq!(
        stamp_of(&mut w, "stamp-plain", "stamp-secret").await,
        Some(PaneAuthor {
            tag: "stamp-plain".into(),
            local_only: false
        })
    );
}

#[tokio::test]
async fn an_author_in_a_phi_repo_is_stamped_local_only_and_one_outside_is_not() {
    let mut w = world_with(PaneWritePolicy {
        phi_repos: vec!["admin-portal".into()],
        ..Default::default()
    });
    w.sessions.lock().unwrap().set_focus_registry(vec![
        meta("stamp-phi", "/code/admin-portal"),
        meta("stamp-phi-wt", "/code/admin-portal-feat-x/app"),
        meta("stamp-blog", "/code/blog"),
    ]);
    for tag in ["stamp-phi", "stamp-phi-wt", "stamp-blog"] {
        w.seed(tag);
    }
    for (tag, local_only) in [
        ("stamp-phi", true),
        ("stamp-phi-wt", true),
        ("stamp-blog", false),
    ] {
        assert_eq!(
            stamp_of(&mut w, tag, tag).await,
            Some(PaneAuthor {
                tag: tag.into(),
                local_only
            }),
            "{tag}"
        );
    }
}

#[tokio::test]
async fn on_a_work_egress_host_every_authors_content_is_stamped_local_only() {
    let mut w = world_with(PaneWritePolicy {
        work_egress: true,
        ..Default::default()
    });
    w.seed("stamp-work");
    assert_eq!(
        stamp_of(&mut w, "stamp-work", "stamp-work").await,
        Some(PaneAuthor {
            tag: "stamp-work".into(),
            local_only: true
        })
    );
}

#[test]
fn a_phi_scoped_author_keeps_the_frame_off_the_uplink_even_when_its_own_tag_is_shareable() {
    let mut scope = PhiScope::new(vec!["admin-portal".into()]);
    scope.refresh(&[
        meta("shareable-pane", "/code/blog"),
        meta("phi-author", "/code/admin-portal"),
        meta("blog-author", "/code/blog"),
    ]);
    let frame = |author: Option<PaneAuthor>| ServerMsg::PaneContent {
        tag: "shareable-pane".into(),
        pane_id: "notes".into(),
        content: PaneContentWire::Text { text: "x".into() },
        freshness: None,
        address: None,
        author,
    };
    let by = |tag: &str| {
        Some(PaneAuthor {
            tag: tag.into(),
            local_only: false,
        })
    };
    assert!(
        scope.strip(frame(by("blog-author"))).is_some(),
        "control: a shareable author's frame in a shareable pane passes the scope"
    );
    assert!(scope.strip(frame(None)).is_some(), "control: no author");
    assert!(
        scope.strip(frame(by("phi-author"))).is_none(),
        "a PHI author's content stays home"
    );
    assert!(
        scope.strip(frame(by("not-in-the-registry"))).is_none(),
        "an author the registry does not hold cannot be classified"
    );
}

// ── Perri's and the coordinator's tools keep working across focuses ──────────

/// A Perri focus with the standard layout, and the broadcasts that cost drained.
async fn perri_focus(w: &mut World) {
    w.panes.lock().unwrap().get_or_init("perri");
    let out = call(
        &w.state,
        "nostromo.apply_layout",
        json!({ "name": "perri-standard" }),
        Some("perri"),
    )
    .await;
    assert_eq!(out["ok"], true, "{out}");
    let _ = w.frames();
}

/// `perri.load_pr` without `highlights` for `view_id: perri` (nothing but the
/// PR's identity: the caller's text is not in it).
fn load_without_highlights() -> Value {
    json!({ "number": 42, "repo": "acme/web", "view_id": "perri" })
}

/// `perri.load_pr` with `highlights`: free text the caller wrote.
fn load_with_highlights(text: &str) -> Value {
    json!({ "number": 42, "repo": "acme/web", "highlights": text, "view_id": "perri" })
}

fn coordinator() -> PaneAuthor {
    PaneAuthor {
        tag: "coordinator".into(),
        local_only: false,
    }
}

#[tokio::test]
async fn the_coordinator_loads_a_pr_into_perris_focus_with_no_flag_and_is_named_as_the_author() {
    let mut w = world();
    perri_focus(&mut w).await;

    let out = call(
        &w.state,
        "perri.load_pr",
        load_without_highlights(),
        Some("coordinator"),
    )
    .await;

    assert_eq!(
        out["ok"], true,
        "never not_your_focus for Perri's own tool without highlights: {out}"
    );
    let frames = w.frames();
    let content = pane_content_frames(&frames);
    assert!(
        content.iter().any(|(t, _, _, _)| *t == "perri"),
        "the load repainted Perri's focus: {frames:?}"
    );
    for (_, pane, _, author) in &content {
        assert_eq!(*author, Some(&coordinator()), "pane {pane}");
    }
}

#[tokio::test]
async fn highlights_into_another_focus_are_refused_with_no_flag_and_nothing_happens() {
    let mut w = world();
    perri_focus(&mut w).await;
    let before = w.snapshot("perri");

    let out = call(
        &w.state,
        "perri.load_pr",
        load_with_highlights(MARKER),
        Some("coordinator"),
    )
    .await;

    assert_eq!(out, not_your_focus());
    assert!(w.nothing_was_broadcast(), "a refused load sent a frame");
    assert_eq!(w.snapshot("perri"), before, "Perri's focus changed");
    let pinned = call(
        &w.state,
        "perri.get_current_pr",
        json!({ "view_id": "perri" }),
        Some("perri"),
    )
    .await;
    assert!(pinned.is_null(), "a refused load pinned a PR: {pinned}");
    assert_eq!(
        log_lines("WARN", &["perri.load_pr", "coordinator", "perri"]).len(),
        1,
        "one WARN naming tool, author and target"
    );
    assert!(!all_logs().contains(MARKER), "content reached the logs");
}

#[tokio::test]
async fn highlights_from_a_caller_the_daemon_cannot_place_are_refused_flag_or_no_flag() {
    for qa in [false, true] {
        let mut w = if qa { world_qa() } else { world() };
        perri_focus(&mut w).await;
        let before = w.snapshot("perri");
        for caller in [None, Some("")] {
            let out = call(
                &w.state,
                "perri.load_pr",
                load_with_highlights(MARKER),
                caller,
            )
            .await;
            assert_eq!(
                out,
                json!({ "error": "unidentified_caller" }),
                "caller {caller:?}, qa flag {qa}"
            );
            assert!(w.nothing_was_broadcast(), "caller {caller:?}, qa flag {qa}");
            assert_eq!(
                w.snapshot("perri"),
                before,
                "caller {caller:?}, qa flag {qa}"
            );
        }
    }
}

#[tokio::test]
async fn highlights_into_the_callers_own_focus_land_and_are_named_as_the_author() {
    let mut w = world();
    perri_focus(&mut w).await;

    let out = call(
        &w.state,
        "perri.load_pr",
        load_with_highlights(MARKER),
        Some("perri"),
    )
    .await;

    assert_eq!(out["ok"], true, "{out}");
    let frames = w.frames();
    let content = pane_content_frames(&frames);
    assert!(
        content.iter().any(|(t, _, c, a)| *t == "perri"
            && matches!(c, PaneContentWire::Text { text } if text == MARKER)
            && *a
                == Some(&PaneAuthor {
                    tag: "perri".into(),
                    local_only: false
                })),
        "the highlights landed in the caller's own focus: {frames:?}"
    );
}

#[tokio::test]
async fn with_the_qa_flag_on_highlights_may_cross_focuses_and_rule_3_still_applies() {
    let mut w = world_qa();
    perri_focus(&mut w).await;
    w.mark_sensitive("coordinator");

    let out = call(
        &w.state,
        "perri.load_pr",
        load_with_highlights(MARKER),
        Some("coordinator"),
    )
    .await;

    assert_eq!(out["ok"], true, "{out}");
    let frames = w.frames();
    let content = pane_content_frames(&frames);
    assert!(
        content.iter().any(|(t, _, c, _)| *t == "perri"
            && matches!(c, PaneContentWire::Text { text } if text == MARKER)),
        "{frames:?}"
    );
    for (_, pane, _, author) in &content {
        assert_eq!(
            *author,
            Some(&PaneAuthor {
                tag: "coordinator".into(),
                local_only: true
            }),
            "pane {pane}"
        );
    }
    assert_eq!(
        log_lines("INFO", &["perri.load_pr", "coordinator", "perri"]).len(),
        1
    );
    assert!(!all_logs().contains(MARKER), "content reached the logs");
}

#[tokio::test]
async fn a_sensitive_coordinator_loading_a_pr_stamps_its_content_local_only() {
    let mut w = world();
    perri_focus(&mut w).await;
    w.mark_sensitive("coordinator");

    let out = call(
        &w.state,
        "perri.load_pr",
        load_without_highlights(),
        Some("coordinator"),
    )
    .await;

    assert_eq!(out["ok"], true, "{out}");
    let frames = w.frames();
    let content = pane_content_frames(&frames);
    assert!(!content.is_empty(), "{frames:?}");
    for (_, pane, _, author) in &content {
        assert_eq!(
            *author,
            Some(&PaneAuthor {
                tag: "coordinator".into(),
                local_only: true
            }),
            "pane {pane}"
        );
    }
}

#[tokio::test]
async fn a_load_or_clear_from_a_caller_the_daemon_cannot_place_is_stamped_local_only_never_unstamped(
) {
    // They keep working (a view_id names the focus), but the content is not
    // judged by the target focus alone: an unknown author is local only.
    for caller in [None, Some("")] {
        let mut w = world();
        perri_focus(&mut w).await;

        let loaded = call(&w.state, "perri.load_pr", load_without_highlights(), caller).await;
        assert_eq!(loaded["ok"], true, "caller {caller:?}: {loaded}");
        let frames = w.frames();
        let content = pane_content_frames(&frames);
        assert!(!content.is_empty(), "{frames:?}");
        for (_, pane, _, author) in &content {
            assert_eq!(
                *author,
                Some(&PaneAuthor {
                    tag: String::new(),
                    local_only: true
                }),
                "load_pr, caller {caller:?}, pane {pane}"
            );
        }

        let cleared = call(
            &w.state,
            "perri.clear_current_pr",
            json!({ "view_id": "perri" }),
            caller,
        )
        .await;
        assert_eq!(cleared["ok"], true, "caller {caller:?}: {cleared}");
        let frames = w.frames();
        let content = pane_content_frames(&frames);
        assert!(!content.is_empty(), "{frames:?}");
        for (_, pane, _, author) in &content {
            assert_eq!(
                *author,
                Some(&PaneAuthor {
                    tag: String::new(),
                    local_only: true
                }),
                "clear_current_pr, caller {caller:?}, pane {pane}"
            );
        }
    }
}

#[tokio::test]
async fn the_coordinator_clears_the_pr_under_review_in_perris_focus_with_no_flag() {
    let mut w = world();
    perri_focus(&mut w).await;
    let loaded = call(
        &w.state,
        "perri.load_pr",
        load_without_highlights(),
        Some("coordinator"),
    )
    .await;
    assert_eq!(loaded["ok"], true, "{loaded}");
    let _ = w.frames();

    let out = call(
        &w.state,
        "perri.clear_current_pr",
        json!({ "view_id": "perri" }),
        Some("coordinator"),
    )
    .await;

    assert_eq!(
        out["ok"], true,
        "never not_your_focus for Perri's own tool: {out}"
    );
    let frames = w.frames();
    let content = pane_content_frames(&frames);
    assert!(!content.is_empty(), "the panes were re-pushed: {frames:?}");
    for (_, pane, _, author) in &content {
        assert_eq!(*author, Some(&coordinator()), "pane {pane}");
    }
}

#[tokio::test]
async fn perri_record_verdict_is_not_a_pane_tool_and_is_never_refused_for_the_own_focus_rule() {
    // It records a verdict for a PR; it names no pane and is not gated. (The
    // bare test daemon has no authored-PR list, so a registered caller gets
    // `not_supported`: what matters is that the own-focus rule is not what
    // answers.)
    let w = world();
    w.sessions
        .lock()
        .unwrap()
        .set_focus_registry(vec![meta("coordinator", "/code/blog")]);
    let out = call(
        &w.state,
        "perri.record_verdict",
        json!({
            "repo": "acme/web", "pr": 42, "verdict": "comment",
            "head_sha": "a".repeat(40),
        }),
        Some("coordinator"),
    )
    .await;
    assert_ne!(out["error"], "not_your_focus", "{out}");
    assert_eq!(out["error"], "not_supported", "{out}");
}

// ── reading stays open, and never carries another focus's pane content ───────

#[tokio::test]
async fn other_sessions_reading_a_sensitive_focus_get_structure_and_never_its_pane_content() {
    let mut w = world();
    w.seed("sens-reader");
    w.mark_sensitive("sens-reader");
    let secret = "SECRET-PANE-CONTENT-5521";
    let written = call(
        &w.state,
        "nostromo.set_pane_content",
        json!({
            "view_id": "sens-reader", "pane_id": "notes",
            "content": { "type": "text", "text": secret },
        }),
        Some("sens-reader"),
    )
    .await;
    assert_eq!(written["ok"], true, "{written}");
    assert!(
        format!("{:?}", w.frames()).contains(secret),
        "control: the content did go out as a pane frame"
    );

    let reads = [
        (
            "nostromo.get_view_state",
            json!({ "view_id": "sens-reader" }),
        ),
        ("nostromo.get_view_state", json!({ "view_id": "perri" })),
        (
            "nostromo.get_render_state",
            json!({ "view_id": "sens-reader" }),
        ),
        ("nostromo.list_views", json!({})),
        ("nostromo.get_self", json!({})),
        ("perri.get_state", json!({ "view_id": "sens-reader" })),
        ("perri.get_current_pr", json!({ "view_id": "sens-reader" })),
    ];
    for (tool, args) in reads {
        let out = call(&w.state, tool, args, Some("some-other-session")).await;
        let text = out.to_string();
        assert!(
            !text.contains(secret),
            "{tool} returned another focus's pane content: {text}"
        );
        assert_ne!(
            out["error"], "not_your_focus",
            "{tool} is open to reads: {text}"
        );
    }

    // Not vacuous: the structure of that focus is readable.
    let structure = call(
        &w.state,
        "nostromo.get_render_state",
        json!({ "view_id": "sens-reader" }),
        Some("some-other-session"),
    )
    .await;
    assert!(
        structure.to_string().contains("notes"),
        "get_render_state names the focus's panes: {structure}"
    );
}

// ── the wire field ────────────────────────────────────────────────────────────

fn pane_content(author: Option<PaneAuthor>) -> ServerMsg {
    ServerMsg::PaneContent {
        tag: "t".into(),
        pane_id: "p".into(),
        content: PaneContentWire::Text { text: "x".into() },
        freshness: None,
        address: None,
        author,
    }
}

#[test]
fn the_author_travels_on_the_pane_content_frame_as_tag_and_local_only() {
    let author = PaneAuthor {
        tag: "cody-a".into(),
        local_only: true,
    };
    let wire = serde_json::to_value(pane_content(Some(author.clone()))).unwrap();
    assert_eq!(
        wire["author"],
        json!({ "tag": "cody-a", "local_only": true })
    );

    let back: ServerMsg = serde_json::from_value(wire).unwrap();
    assert_eq!(
        serde_json::to_value(&back).unwrap(),
        serde_json::to_value(pane_content(Some(author))).unwrap()
    );
    match back {
        ServerMsg::PaneContent { author: got, .. } => assert_eq!(got.unwrap().tag, "cody-a"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_frame_without_an_author_carries_no_author_key_and_an_old_daemons_frame_decodes_without_one() {
    let wire = serde_json::to_value(pane_content(None)).unwrap();
    assert!(wire.get("author").is_none(), "{wire}");
    let back: ServerMsg = serde_json::from_value(wire).unwrap();
    match back {
        ServerMsg::PaneContent { author, .. } => assert_eq!(author, None),
        other => panic!("{other:?}"),
    }
}

// ── what agents are told ──────────────────────────────────────────────────────

#[test]
fn the_instructions_every_session_gets_say_pane_tools_act_on_the_own_focus_only() {
    let text = nostromo::mcp::instructions::nostromo_instructions(None, None);
    assert!(text.contains("OWN focus"), "{text}");
    assert!(text.contains("not_your_focus"), "{text}");
}

#[test]
fn every_gated_tools_description_says_own_focus_and_not_your_focus() {
    let descriptors = tool_descriptors();
    for name in [
        "nostromo.set_pane_content",
        "nostromo.set_pane_layout",
        "nostromo.create_pane",
        "nostromo.reset_panes",
        "nostromo.apply_layout",
        "nostromo.refresh_pane_content",
        "nostromo.show",
        "nostromo.ask_decision",
    ] {
        let d = descriptors
            .iter()
            .find(|d| d["name"] == name)
            .unwrap_or_else(|| panic!("no descriptor for {name}"));
        let description = d["description"].as_str().unwrap().to_lowercase();
        assert!(
            description.contains("not_your_focus"),
            "{name}: {description}"
        );
        assert!(description.contains("own focus"), "{name}: {description}");
    }
}

#[test]
fn no_gated_tool_description_invites_writing_into_another_focus() {
    let descriptors = tool_descriptors();
    for d in descriptors.iter().filter(|d| {
        d["name"]
            .as_str()
            .is_some_and(|n| Gated::all_names().contains(&n))
    }) {
        let text = d.to_string().to_lowercase();
        for invitation in [
            "perri pane",
            "another focus's pane",
            "another focus's content",
            "other focus's pane",
            "into another focus",
            "to another focus",
            "in another focus",
        ] {
            assert!(!text.contains(invitation), "{}: {invitation}", d["name"]);
        }
    }
}

impl Gated {
    fn all_names() -> [&'static str; 8] {
        [
            "nostromo.set_pane_content",
            "nostromo.set_pane_layout",
            "nostromo.create_pane",
            "nostromo.reset_panes",
            "nostromo.apply_layout",
            "nostromo.refresh_pane_content",
            "nostromo.show",
            "nostromo.ask_decision",
        ]
    }
}

#[test]
fn the_pane_docs_document_the_flag_and_the_refusal() {
    let panes =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/docs/mcp/panes.md")).unwrap();
    for needle in [
        "allow_cross_focus_pane_writes",
        "[qa]",
        "not_your_focus",
        "unidentified_caller",
        // `highlights` is a pane write, not a cross-focus exception.
        "`highlights`",
        // The identity assumption and the bug that tracks it.
        "`pty_id` the MCP client sends in its hello line",
        "mcp-caller-identity-is-self-declared",
        // What "no session can turn the flag on" rests on.
        "outside this rule",
    ] {
        assert!(panes.contains(needle), "docs/mcp/panes.md misses {needle}");
    }
    let tools =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/docs/mcp/tools.md")).unwrap();
    assert!(
        tools.contains("not_your_focus"),
        "docs/mcp/tools.md misses not_your_focus"
    );
}
