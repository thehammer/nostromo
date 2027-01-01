//! Agent visuals, Mac side (V-S1 D1): the `nostromo.show_picture` tool, driven
//! from the outside against a daemon-hosted MCP state.
//!
//! The contract is `docs/agent-visuals.md` ("The tool", the refusal codes in
//! the order they are checked, "The path policy", "The store", "Caps"). Every
//! refusal code has a test that triggers exactly that code and checks the three
//! things a refusal owes: the code, nothing left in the store, and no file name
//! or path anywhere in the reply. The working tree, the file names and the
//! store all carry the canary `zq7canary-ZQ7`, so a leak shows.
//!
//! Source pictures are generated in-process (`tests/support/visual_sources.rs`);
//! no binary fixture is committed.
//!
//! No test touches the real `~/.nostromo`: the store is a temp folder passed to
//! `VisualStore` directly, and the working tree is a temp folder.

use std::fs::{self, File};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};
use nostromo::ipc::devices::Egress;
use nostromo::ipc::pane_registry::PaneRegistry;
use nostromo::ipc::protocol::FocusMeta;
use nostromo::ipc::SessionManager;
use nostromo::mcp::tools::show_picture::show_picture;
use nostromo::mcp::tools::{dispatch, tool_descriptors, tool_descriptors_for, ToolResult};
use nostromo::mcp::{DaemonMcpBackend, McpSharedState, PaneWritePolicy, VisualPolicy};
use nostromo::visuals::encode::{run_encoder, Encoded, Media};
use nostromo::visuals::path_policy::{judge_real_path, PathContext};
use nostromo::visuals::store::{VisualMeta, VisualStore};
use serde_json::{json, Value};

#[path = "support/visual_sources.rs"]
mod make;

const CANARY: &str = "zq7canary-ZQ7";
const TAG: &str = "cody-focus-1";
const SHOT: &str = "zq7canary-ZQ7-shot.png";
const MIB: u64 = 1024 * 1024;

/// `NOSTROMO_VISUAL_ENCODE_MAX_BYTES` is process-global. Every call takes the
/// shared side; the one test that sets the variable takes the exclusive side.
static ENV_SEAM: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

// ── the rig ──────────────────────────────────────────────────────────────────

/// Writes into the store folder before the store opens.
type Prefill = Arc<dyn Fn(&Path) + Send + Sync>;

#[derive(Clone)]
struct Opts {
    linked: bool,
    egress: Egress,
    share_transcripts: bool,
    share_pictures: bool,
    phi_repos: Vec<String>,
    /// The C1 flag: the primary's Welcome listed `agent_visuals_v1`.
    primary_ready: bool,
    allow_cross_focus: bool,
    agent: &'static str,
    is_built_in: bool,
    register_focus: bool,
    /// The working tree, under the temp folder.
    tree: &'static str,
    /// Written into the store folder before the store opens.
    prefill: Option<Prefill>,
    /// Seconds added to the store's clock.
    clock_offset: Option<Arc<AtomicI64>>,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            linked: true,
            egress: Egress::Personal,
            share_transcripts: true,
            share_pictures: true,
            phi_repos: vec!["admin-portal".to_string()],
            primary_ready: true,
            allow_cross_focus: false,
            agent: "cody",
            is_built_in: false,
            register_focus: true,
            tree: "work-ZQ7",
            prefill: None,
            clock_offset: None,
        }
    }
}

struct Rig {
    state: McpSharedState,
    mgr: Arc<Mutex<SessionManager>>,
    ready: Arc<AtomicBool>,
    store: Arc<VisualStore>,
    store_dir: PathBuf,
    tree: PathBuf,
    tmp: tempfile::TempDir,
}

impl Rig {
    fn open() -> Rig {
        Rig::new(Opts::default())
    }

    fn new(o: Opts) -> Rig {
        let tmp = tempfile::Builder::new()
            .prefix("zq7canary-ZQ7-")
            .tempdir()
            .unwrap();
        let tree = tmp.path().join(o.tree);
        fs::create_dir_all(&tree).unwrap();
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();
        let store_dir = tmp.path().join("store-zq7");
        if let Some(prefill) = &o.prefill {
            prefill(&store_dir);
        }
        let store = Arc::new(match &o.clock_offset {
            Some(offset) => {
                let offset = Arc::clone(offset);
                VisualStore::open_with_clock(
                    store_dir.clone(),
                    Arc::new(move || Utc::now() + Duration::seconds(offset.load(Ordering::SeqCst))),
                )
            }
            None => VisualStore::open(store_dir.clone()),
        });

        let mut mgr = SessionManager::with_store_path(state_dir.join("sessions.json"));
        if o.register_focus {
            mgr.set_focus_registry(vec![focus(TAG, o.agent, o.is_built_in, &tree)]);
        }
        let mgr = Arc::new(Mutex::new(mgr));
        let ready = Arc::new(AtomicBool::new(o.primary_ready));
        let (broadcast_tx, _rx) = tokio::sync::broadcast::channel(16);
        let backend = DaemonMcpBackend {
            pane_registry: Arc::new(Mutex::new(PaneRegistry::with_store_path(
                state_dir.join("panes.json"),
            ))),
            session_mgr: Arc::clone(&mgr),
            broadcast_tx,
            perri: nostromo::mcp::PerriDaemonState::default(),
            decisions: Arc::new(Mutex::new(
                nostromo::ipc::decisions::DecisionRegistry::default(),
            )),
            tickets: Default::default(),
            tracker: Default::default(),
            terminals: nostromo::terminal::TerminalAgentApi::in_memory(),
            pane_policy: PaneWritePolicy {
                allow_cross_focus: o.allow_cross_focus,
                ..Default::default()
            },
            visuals: VisualPolicy {
                linked: o.linked,
                egress: o.egress,
                share_transcripts: o.share_transcripts,
                share_pictures: o.share_pictures,
                phi_repos: o.phi_repos.clone(),
                primary_shows_visuals: Arc::clone(&ready),
                store: Arc::clone(&store),
            },
        };
        Rig {
            state: McpSharedState::for_daemon(backend),
            mgr,
            ready,
            store,
            store_dir,
            tree,
            tmp,
        }
    }

    /// Write `bytes` at `rel` inside the working tree.
    fn file(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let path = self.tree.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        path
    }

    /// A small good PNG in the working tree.
    fn shot(&self) -> PathBuf {
        self.file(SHOT, &make::png(&make::smooth(20, 10)))
    }

    fn mark_kept(&self) {
        let tags = self.mgr.lock().unwrap().sensitive_tags();
        tags.mark_tag(TAG);
        assert!(
            tags.device_access(TAG, "cody").withheld,
            "precondition: a marked focus is withheld from devices"
        );
    }

    fn mark_network_driven(&self, tag: &str) {
        self.mgr
            .lock()
            .unwrap()
            .sensitive_tags()
            .mark_network_driven(tag);
    }

    /// Everything in the store folder except the index.
    fn store_files(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.store_dir)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .filter(|n| n != "index.jsonl")
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    fn index(&self) -> String {
        fs::read_to_string(self.store_dir.join("index.jsonl")).unwrap_or_default()
    }

    fn assert_store_empty(&self) {
        assert_eq!(
            self.store_files(),
            Vec::<String>::new(),
            "no picture, no stray file"
        );
        assert!(
            self.index().trim().is_empty(),
            "no index line: {}",
            self.index()
        );
    }
}

fn focus(tag: &str, agent: &str, is_built_in: bool, dir: &Path) -> FocusMeta {
    FocusMeta {
        tag: tag.into(),
        display_name: tag.into(),
        agent_name: agent.into(),
        project_name: None,
        org: None,
        is_built_in,
        session_summary: None,
        label: None,
        project_path: Some(dir.to_string_lossy().into_owned()),
        select_for_client: None,
        initial_model: None,
        initial_effort: None,
        no_codebase: None,
        cwd: Some(dir.to_string_lossy().into_owned()),
        keep_running: None,
        started_from: None,
    }
}

fn args(path: &Path) -> Value {
    json!({
        "path": path.to_string_lossy(),
        "description": "A red square on a white background",
        "title": "Red square",
    })
}

async fn call(rig: &Rig, args: &Value, pty: Option<&str>) -> Value {
    let _shared = ENV_SEAM.read().await;
    show_picture(&rig.state, args, pty).await
}

/// A refusal: `ok` false, the code, nothing stored, and the reply names
/// neither the file, its folder, nor anything in `also_absent`.
fn assert_refused(rig: &Rig, resp: &Value, code: &str, also_absent: &[&str]) {
    assert_eq!(resp["ok"], json!(false), "{resp}");
    assert_eq!(resp["error"], json!(code), "{resp}");
    assert!(resp["detail"].is_string(), "{resp}");
    assert!(resp.get("visual_id").is_none(), "{resp}");
    let text = resp.to_string();
    let lower = text.to_lowercase();
    assert!(
        !lower.contains("zq7"),
        "the reply names the file or its folder: {text}"
    );
    assert!(
        !text.contains(rig.tmp.path().to_string_lossy().as_ref()),
        "{text}"
    );
    for s in also_absent {
        assert!(!text.contains(s), "the reply repeats {s:?}: {text}");
    }
    rig.assert_store_empty();
}

fn is_visual_id(id: &str) -> bool {
    id.strip_prefix("v_").is_some_and(|rest| {
        rest.len() == 22
            && rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

// ── refusals, in the order the doc lists them ────────────────────────────────

#[tokio::test]
async fn a_caller_that_cannot_be_placed_is_refused_unidentified_caller() {
    let rig = Rig::open();
    let png = rig.shot();
    for pty in [None, Some("")] {
        let resp = call(&rig, &args(&png), pty).await;
        assert_refused(&rig, &resp, "unidentified_caller", &[]);
    }
}

#[tokio::test]
async fn another_focus_is_refused_not_your_focus_even_when_cross_focus_writes_are_allowed() {
    for allow_cross_focus in [false, true] {
        let rig = Rig::new(Opts {
            allow_cross_focus,
            ..Opts::default()
        });
        let png = rig.shot();
        let mut a = args(&png);
        a["view_id"] = json!("some-other-focus");
        let resp = call(&rig, &a, Some(TAG)).await;
        assert_refused(&rig, &resp, "not_your_focus", &["some-other-focus"]);
    }
}

#[tokio::test]
async fn naming_your_own_focus_is_not_refused_as_not_your_focus() {
    let rig = Rig::new(Opts {
        primary_ready: false,
        ..Opts::default()
    });
    let png = rig.shot();
    let mut a = args(&png);
    a["view_id"] = json!(TAG);
    let resp = call(&rig, &a, Some(TAG)).await;
    assert_refused(&rig, &resp, "primary_not_ready", &[]);
}

#[tokio::test]
async fn a_built_in_focus_is_refused_built_in_focus() {
    // By tag (Perri, with nothing in the registry), by agent, and by the registry's flag.
    let rig = Rig::open();
    let png = rig.shot();
    for tag in ["perri", "fred", "teri", "huey", "mother"] {
        let resp = call(&rig, &args(&png), Some(tag)).await;
        assert_refused(&rig, &resp, "built_in_focus", &[]);
    }
    for (agent, is_built_in) in [("fred", false), ("mother", false), ("cody", true)] {
        let rig = Rig::new(Opts {
            agent,
            is_built_in,
            ..Opts::default()
        });
        let png = rig.shot();
        let resp = call(&rig, &args(&png), Some(TAG)).await;
        assert_refused(&rig, &resp, "built_in_focus", &[]);
    }
}

#[tokio::test]
async fn a_session_a_network_peer_is_steering_is_refused_network_driven() {
    let rig = Rig::open();
    let png = rig.shot();
    rig.mark_network_driven(TAG);
    let resp = call(&rig, &args(&png), Some(TAG)).await;
    assert_refused(&rig, &resp, "network_driven", &[]);
}

#[tokio::test]
async fn a_mac_that_is_not_linked_is_refused_not_shown_from_this_mac() {
    let rig = Rig::new(Opts {
        linked: false,
        ..Opts::default()
    });
    let png = rig.shot();
    let resp = call(&rig, &args(&png), Some(TAG)).await;
    assert_refused(&rig, &resp, "not_shown_from_this_mac", &[]);
}

#[tokio::test]
async fn a_work_mac_is_refused_work_mac() {
    let rig = Rig::new(Opts {
        egress: Egress::Work,
        ..Opts::default()
    });
    let png = rig.shot();
    let resp = call(&rig, &args(&png), Some(TAG)).await;
    assert_refused(&rig, &resp, "work_mac", &[]);
}

#[tokio::test]
async fn while_the_primary_has_not_listed_the_feature_nothing_is_offered() {
    let rig = Rig::new(Opts {
        primary_ready: false,
        ..Opts::default()
    });
    let png = rig.shot();
    let resp = call(&rig, &args(&png), Some(TAG)).await;
    assert_refused(&rig, &resp, "primary_not_ready", &[]);

    // The flag turns true (the uplink's Welcome listed it): the same call now offers.
    rig.ready.store(true, Ordering::SeqCst);
    let resp = call(&rig, &args(&png), Some(TAG)).await;
    assert_eq!(resp["ok"], json!(true), "{resp}");
    assert_eq!(rig.store_files().len(), 1);
}

#[tokio::test]
async fn a_mac_that_does_not_share_transcripts_is_refused_transcripts_off() {
    let rig = Rig::new(Opts {
        share_transcripts: false,
        ..Opts::default()
    });
    let png = rig.shot();
    let resp = call(&rig, &args(&png), Some(TAG)).await;
    assert_refused(&rig, &resp, "transcripts_off", &[]);
}

#[tokio::test]
async fn the_pictures_switch_alone_decides_pictures_off() {
    // Everything else is open: only `share_pictures` is false.
    let rig = Rig::new(Opts {
        share_pictures: false,
        ..Opts::default()
    });
    let png = rig.shot();
    let resp = call(&rig, &args(&png), Some(TAG)).await;
    assert_refused(&rig, &resp, "pictures_off", &[]);
}

#[tokio::test]
async fn a_kept_focus_is_refused_focus_kept() {
    let rig = Rig::open();
    let png = rig.shot();
    rig.mark_kept();
    let resp = call(&rig, &args(&png), Some(TAG)).await;
    assert_refused(&rig, &resp, "focus_kept", &[]);
}

#[tokio::test]
async fn a_focus_the_registry_does_not_hold_is_refused_focus_kept() {
    let rig = Rig::open();
    let png = rig.shot();
    let resp = call(&rig, &args(&png), Some("ghost-focus-9")).await;
    assert_refused(&rig, &resp, "focus_kept", &[]);

    let rig = Rig::new(Opts {
        register_focus: false,
        ..Opts::default()
    });
    let png = rig.shot();
    let resp = call(&rig, &args(&png), Some(TAG)).await;
    assert_refused(&rig, &resp, "focus_kept", &[]);
}

#[tokio::test]
async fn a_focus_in_a_protected_repository_is_refused_protected_repository() {
    let rig = Rig::new(Opts {
        tree: "admin-portal/work-ZQ7",
        ..Opts::default()
    });
    let png = rig.shot();
    let resp = call(&rig, &args(&png), Some(TAG)).await;
    assert_refused(&rig, &resp, "protected_repository", &["admin-portal"]);
}

#[tokio::test]
async fn a_file_inside_a_protected_repository_is_refused_protected_repository() {
    // The focus itself is not protected; the file sits in a git repository named
    // for a protected one.
    let rig = Rig::open();
    rig.file("admin-portal/.git/HEAD", b"ref: refs/heads/main\n");
    let png = rig.file(
        "admin-portal/zq7canary-ZQ7-shot.png",
        &make::png(&make::smooth(8, 8)),
    );
    let resp = call(&rig, &args(&png), Some(TAG)).await;
    // The `.git` folder is part of the tree: only the PNG may have been refused,
    // and the store holds nothing besides.
    assert_refused(&rig, &resp, "protected_repository", &["admin-portal"]);
}

#[tokio::test]
async fn a_description_is_required() {
    let rig = Rig::open();
    let png = rig.shot();
    let path = png.to_string_lossy().to_string();
    for a in [
        json!({"path": path}),
        json!({"path": path, "description": ""}),
        json!({"path": path, "description": "  \n\t "}),
        json!({"path": path, "description": null}),
    ] {
        let resp = call(&rig, &a, Some(TAG)).await;
        assert_refused(&rig, &resp, "description_required", &[]);
    }
}

#[tokio::test]
async fn text_over_its_limit_is_refused_text_too_long() {
    let rig = Rig::open();
    let png = rig.shot();
    let path = png.to_string_lossy().to_string();
    // Words with spaces: a very long unbroken token would be redacted, not refused.
    let title_121 = format!("{}c", "ab ".repeat(40));
    assert_eq!(title_121.chars().count(), 121);
    let description_501 = format!("{}x", "word ".repeat(100));
    assert_eq!(description_501.chars().count(), 501);

    let resp = call(
        &rig,
        &json!({"path": path, "description": "fine", "title": title_121}),
        Some(TAG),
    )
    .await;
    assert_refused(&rig, &resp, "text_too_long", &[]);

    let resp = call(
        &rig,
        &json!({"path": path, "description": description_501}),
        Some(TAG),
    )
    .await;
    assert_refused(&rig, &resp, "text_too_long", &[]);
}

#[tokio::test]
async fn a_url_or_a_missing_path_is_refused_not_a_path() {
    let rig = Rig::open();
    let some = |path: Value| json!({"path": path, "description": "a picture"});
    let cases = [
        some(json!("https://example.com/zq7canary-ZQ7.png")),
        some(json!("http://example.com/a.png")),
        some(json!("file:///etc/passwd")),
        some(json!("data:image/png;base64,iVBORw0KGgo=")),
        some(json!("")),
        some(json!("   ")),
        some(json!(42)),
        json!({"description": "a picture"}),
    ];
    for a in cases {
        let resp = call(&rig, &a, Some(TAG)).await;
        assert_refused(
            &rig,
            &resp,
            "not_a_path",
            &["example.com", "etc/passwd", "iVBOR", "data:"],
        );
    }
}

#[tokio::test]
async fn a_file_outside_the_working_tree_is_refused_path_not_allowed() {
    let rig = Rig::open();
    // A real, readable, non-empty file that is in no allowed root.
    let outside = Path::new("/etc/passwd");
    assert!(fs::metadata(outside).map(|m| m.len() > 0).unwrap_or(false));
    let resp = call(&rig, &args(outside), Some(TAG)).await;
    assert_refused(&rig, &resp, "path_not_allowed", &["passwd", "/etc"]);

    // A symlink inside the tree is judged by where it leads.
    let link = rig.tree.join("zq7canary-ZQ7-link.png");
    symlink(outside, &link).unwrap();
    let resp = call(&rig, &args(&link), Some(TAG)).await;
    assert_refused(&rig, &resp, "path_not_allowed", &["passwd", "/etc"]);
}

#[tokio::test]
async fn a_file_in_a_hidden_folder_is_refused_path_not_allowed() {
    let rig = Rig::open();
    let good = make::png(&make::smooth(8, 8));
    for rel in [
        ".hidden-ZQ7/pic.png",
        ".git/pic.png",
        ".claude/pic.png",
        "sub/.ssh/pic.png",
        "sub/.secret.png",
    ] {
        let path = rig.file(rel, &good);
        let resp = call(&rig, &args(&path), Some(TAG)).await;
        // Only the hidden file is on disk besides the index: the store stays empty.
        assert_refused(
            &rig,
            &resp,
            "path_not_allowed",
            &[".hidden", ".secret", ".ssh"],
        );
    }
}

#[test]
fn nothing_under_a_dot_directory_of_the_home_may_be_shown_and_roots_are_matched_by_component() {
    let tmp = tempfile::Builder::new()
        .prefix("zq7canary-ZQ7-")
        .tempdir()
        .unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let home = root.join("home");
    fs::create_dir_all(home.join(".ssh")).unwrap();
    fs::create_dir_all(home.join("projects")).unwrap();
    // A root that contains the home is no root: nothing in the home is shown through it.
    let mut ctx = PathContext {
        cwd: None,
        project_path: None,
        temp_roots: vec![root.clone()],
        home: Some(home.clone()),
        phi_repos: Vec::new(),
        spaces_root: None,
    };
    assert_eq!(
        judge_real_path(&home.join("projects/pic.png"), &ctx).map_err(|r| r.code),
        Err("path_not_allowed")
    );
    ctx.temp_roots = vec![home.join("projects")];
    for hidden in [".ssh/id.png", ".aws/credentials.png", ".config/x/y.png"] {
        assert_eq!(
            judge_real_path(&home.join(hidden), &ctx).map_err(|r| r.code),
            Err("path_not_allowed"),
            "{hidden}"
        );
    }
    assert!(judge_real_path(&home.join("projects/pic.png"), &ctx).is_ok());
    // The root itself is not under it, and a sibling that only shares a name prefix is not either.
    assert_eq!(
        judge_real_path(&root, &ctx).map_err(|r| r.code),
        Err("path_not_allowed")
    );
    let lookalike = PathBuf::from(format!("{}-evil/pic.png", root.display()));
    assert_eq!(
        judge_real_path(&lookalike, &ctx).map_err(|r| r.code),
        Err("path_not_allowed")
    );
}

#[tokio::test]
async fn a_missing_file_is_refused_not_found() {
    let rig = Rig::open();
    let missing = rig.tree.join("zq7canary-ZQ7-missing.png");
    let resp = call(&rig, &args(&missing), Some(TAG)).await;
    assert_refused(&rig, &resp, "not_found", &["missing"]);
}

#[tokio::test]
async fn a_folder_is_refused_not_a_file() {
    let rig = Rig::open();
    let dir = rig.tree.join("zq7canary-ZQ7-folder");
    fs::create_dir_all(&dir).unwrap();
    let resp = call(&rig, &args(&dir), Some(TAG)).await;
    assert_refused(&rig, &resp, "not_a_file", &["folder"]);
}

#[tokio::test]
async fn a_file_that_cannot_be_read_is_refused_unreadable() {
    // A root user reads any file: nothing to refuse.
    // SAFETY: geteuid has no preconditions and touches no memory.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let rig = Rig::open();
    let png = rig.shot();
    fs::set_permissions(&png, fs::Permissions::from_mode(0o000)).unwrap();
    let resp = call(&rig, &args(&png), Some(TAG)).await;
    assert_refused(&rig, &resp, "unreadable", &["shot"]);
}

#[tokio::test]
async fn a_source_over_40_mb_is_refused_source_too_large() {
    let rig = Rig::open();
    let big = rig.tree.join("zq7canary-ZQ7-big.png");
    // Sparse: it costs no disk, and its size is what the check reads.
    let f = File::create(&big).unwrap();
    f.set_len(40 * MIB + 1).unwrap();
    drop(f);
    let resp = call(&rig, &args(&big), Some(TAG)).await;
    assert_refused(&rig, &resp, "source_too_large", &["big"]);
}

#[tokio::test]
async fn a_gif_and_an_empty_file_are_refused_unsupported_type() {
    let rig = Rig::open();
    let cases: [(&str, &[u8]); 3] = [
        (
            "zq7canary-ZQ7-anim.gif",
            b"GIF89a\x01\x00\x01\x00\x80\x00\x00\xff\xff\xff,",
        ),
        // Named like a picture, but it is not one.
        (
            "zq7canary-ZQ7-fake.png",
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
        ),
        ("zq7canary-ZQ7-empty.png", b""),
    ];
    for (name, bytes) in cases {
        let path = rig.file(name, bytes);
        let resp = call(&rig, &args(&path), Some(TAG)).await;
        assert_refused(&rig, &resp, "unsupported_type", &["anim", "fake", "empty"]);
    }
}

#[tokio::test]
async fn an_apng_is_refused_animated() {
    let rig = Rig::open();
    let apng = make::png_with_chunks(
        &make::png(&make::smooth(8, 8)),
        &[make::png_chunk(b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0])],
    );
    let path = rig.file("zq7canary-ZQ7-moving.png", &apng);
    let resp = call(&rig, &args(&path), Some(TAG)).await;
    assert_refused(&rig, &resp, "animated", &["moving"]);
}

#[tokio::test]
async fn a_decompression_bomb_is_refused_too_many_pixels() {
    let rig = Rig::open();
    let path = rig.file(
        "zq7canary-ZQ7-bomb.png",
        &make::png_claiming(30_000, 30_000),
    );
    let started = std::time::Instant::now();
    let resp = call(&rig, &args(&path), Some(TAG)).await;
    assert_refused(&rig, &resp, "too_many_pixels", &["bomb"]);
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}

#[tokio::test]
async fn bytes_that_do_not_decode_are_refused_decode_failed() {
    let rig = Rig::open();
    let mut garbage = make::PNG_SIGNATURE.to_vec();
    garbage.extend_from_slice(b"not image data, only words after a signature");
    let path = rig.file("zq7canary-ZQ7-garbage.png", &garbage);
    let resp = call(&rig, &args(&path), Some(TAG)).await;
    assert_refused(&rig, &resp, "decode_failed", &["garbage"]);
}

/// Removes the seam variable even if the test fails.
struct SeamGuard;

impl Drop for SeamGuard {
    fn drop(&mut self) {
        std::env::remove_var("NOSTROMO_VISUAL_ENCODE_MAX_BYTES");
    }
}

/// The only test that sets the process-global test seam (the delivered-byte
/// cap), alone: it holds the exclusive side of `ENV_SEAM`.
#[tokio::test]
async fn a_picture_that_cannot_be_made_to_fit_is_refused_cannot_fit() {
    let rig = Rig::open();
    let path = rig.file(
        "zq7canary-ZQ7-noise.png",
        &make::png(&make::noise(600, 600)),
    );
    let resp = {
        let _exclusive = ENV_SEAM.write().await;
        let _guard = SeamGuard;
        std::env::set_var("NOSTROMO_VISUAL_ENCODE_MAX_BYTES", "100");
        show_picture(&rig.state, &args(&path), Some(TAG)).await
    };
    assert_refused(&rig, &resp, "cannot_fit", &["noise"]);
}

fn a_png() -> Encoded {
    let mut bytes = make::PNG_SIGNATURE.to_vec();
    bytes.resize(64, 7);
    Encoded {
        width: 2,
        height: 2,
        media: Media::Png,
        bytes,
    }
}

#[tokio::test]
async fn the_fifth_picture_in_one_turn_is_refused_turn_limit() {
    let rig = Rig::open();
    let png = rig.shot();
    let mut ids = Vec::new();
    for n in 1..=4 {
        let resp = call(&rig, &args(&png), Some(TAG)).await;
        assert_eq!(resp["ok"], json!(true), "picture {n}: {resp}");
        ids.push(resp["visual_id"].as_str().unwrap().to_string());
    }
    let resp = call(&rig, &args(&png), Some(TAG)).await;
    assert_eq!(resp["ok"], json!(false), "{resp}");
    assert_eq!(resp["error"], json!("turn_limit"), "{resp}");
    assert!(!resp.to_string().to_lowercase().contains("zq7"), "{resp}");
    // The refusal spent nothing and stored nothing: the four are all there is.
    assert_eq!(rig.store_files().len(), 4);
    for id in ids {
        assert!(rig.store.get(&id).is_some());
    }
}

#[tokio::test]
async fn the_twenty_first_picture_of_the_hour_is_refused_hour_limit() {
    let rig = Rig::open();
    // Twenty offers across five turns, so no turn is full.
    for turn in 1..=5u64 {
        for _ in 0..4 {
            rig.store.offer(TAG, turn, &a_png()).expect("prior offer");
        }
    }
    let png = rig.shot();
    let resp = call(&rig, &args(&png), Some(TAG)).await;
    assert_eq!(resp["ok"], json!(false), "{resp}");
    assert_eq!(resp["error"], json!("hour_limit"), "{resp}");
    assert!(!resp.to_string().to_lowercase().contains("zq7"), "{resp}");
    assert_eq!(rig.store_files().len(), 20, "the refusal stored nothing");

    // Another focus is not held to this focus's count.
    assert!(rig.store.offer("another-focus", 1, &a_png()).is_ok());
}

/// Two unexpired 128 MiB (sparse) pictures: the store holds its 256 MiB.
fn fill_store(dir: &Path, second_expired: bool) {
    fs::create_dir_all(dir).unwrap();
    let now = Utc::now();
    let mut index = String::new();
    for i in 0..2 {
        let id = format!("v_{:A<22}", format!("fill{i}"));
        assert!(is_visual_id(&id));
        let f = File::create(dir.join(format!("{id}.png"))).unwrap();
        f.set_len(128 * MIB).unwrap();
        let expired = second_expired && i == 1;
        let meta = VisualMeta {
            visual_id: id,
            tag: "other-focus".to_string(),
            turn_key: 1,
            created_at: if expired {
                now - Duration::hours(25)
            } else {
                now
            },
            expires_at: if expired {
                now - Duration::hours(1)
            } else {
                now + Duration::hours(12)
            },
            media_type: "image/png".to_string(),
            width: 2,
            height: 2,
            bytes: 128 * MIB,
        };
        index.push_str(&serde_json::to_string(&meta).unwrap());
        index.push('\n');
    }
    fs::write(dir.join("index.jsonl"), index).unwrap();
}

#[tokio::test]
async fn a_store_holding_256_mib_of_unexpired_pictures_refuses_store_full_and_evicts_nothing() {
    let rig = Rig::new(Opts {
        prefill: Some(Arc::new(|dir| fill_store(dir, false))),
        ..Opts::default()
    });
    let held = rig.store_files();
    assert_eq!(held.len(), 2, "precondition: the two held pictures");
    let png = rig.shot();
    let resp = call(&rig, &args(&png), Some(TAG)).await;
    assert_eq!(resp["ok"], json!(false), "{resp}");
    assert_eq!(resp["error"], json!("store_full"), "{resp}");
    assert!(!resp.to_string().to_lowercase().contains("zq7"), "{resp}");
    assert_eq!(
        rig.store_files(),
        held,
        "nothing unexpired is evicted, nothing added"
    );
}

#[test]
fn the_store_refuses_store_full_and_expired_pictures_make_room() {
    // Full of unexpired pictures: refused, and both stay.
    let full = tempfile::tempdir().unwrap();
    let dir = full.path().join("v");
    fill_store(&dir, false);
    let store = VisualStore::open(dir.clone());
    assert_eq!(
        store.offer("t", 1, &a_png()).map_err(|r| r.code),
        Err("store_full")
    );
    assert_eq!(
        fs::read_dir(&dir).unwrap().count(),
        3,
        "two pictures and the index"
    );

    // One of the two has expired: it goes first, and the offer fits.
    let roomy = tempfile::tempdir().unwrap();
    let dir = roomy.path().join("v");
    fill_store(&dir, true);
    let store = VisualStore::open(dir.clone());
    assert!(store.offer("t", 1, &a_png()).is_ok());
    let names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        !names.iter().any(|n| n.starts_with("v_fill1")),
        "the expired picture was swept: {names:?}"
    );
    assert!(names.iter().any(|n| n.starts_with("v_fill0")), "{names:?}");
}

// ── the order the refusals are reported in ───────────────────────────────────

#[tokio::test]
async fn when_several_things_are_wrong_the_first_in_the_documented_order_is_reported() {
    // Each step is wrong in its own way and in every way that comes after it.
    struct Step {
        what: &'static str,
        opts: Opts,
        pty: &'static str,
        view_id: Option<&'static str>,
        mark_network: bool,
        mark_kept: bool,
        /// `None`: no description. Path is a URL (`not_a_path`) when `url_path`.
        description: Option<&'static str>,
        url_path: bool,
        want: &'static str,
    }
    let broken = |linked, egress, ready, transcripts, pictures| Opts {
        linked,
        egress,
        primary_ready: ready,
        share_transcripts: transcripts,
        share_pictures: pictures,
        ..Opts::default()
    };
    let step = |what, opts, want| Step {
        what,
        opts,
        pty: TAG,
        view_id: None,
        mark_network: false,
        mark_kept: false,
        description: None,
        url_path: true,
        want,
    };
    let mut steps = vec![
        Step {
            view_id: Some("elsewhere"),
            mark_network: true,
            pty: "perri",
            ..step(
                "view_id beats the built-in check",
                broken(false, Egress::Work, false, false, false),
                "not_your_focus",
            )
        },
        Step {
            mark_network: true,
            pty: "perri",
            ..step(
                "built-in beats network-driven",
                broken(false, Egress::Work, false, false, false),
                "built_in_focus",
            )
        },
        Step {
            mark_network: true,
            ..step(
                "network-driven beats the policy",
                broken(false, Egress::Work, false, false, false),
                "network_driven",
            )
        },
        step(
            "not linked beats work",
            broken(false, Egress::Work, false, false, false),
            "not_shown_from_this_mac",
        ),
        step(
            "work beats not ready",
            broken(true, Egress::Work, false, false, false),
            "work_mac",
        ),
        step(
            "not ready beats transcripts",
            broken(true, Egress::Personal, false, false, false),
            "primary_not_ready",
        ),
        step(
            "transcripts beats pictures",
            broken(true, Egress::Personal, true, false, false),
            "transcripts_off",
        ),
        step(
            "pictures beats a kept focus",
            broken(true, Egress::Personal, true, true, false),
            "pictures_off",
        ),
    ];
    steps.push(Step {
        mark_kept: true,
        ..step(
            "a kept focus beats protected",
            Opts {
                tree: "admin-portal/work-ZQ7",
                ..Opts::default()
            },
            "focus_kept",
        )
    });
    steps.push(step(
        "a protected focus beats the text rules",
        Opts {
            tree: "admin-portal/work-ZQ7",
            ..Opts::default()
        },
        "protected_repository",
    ));
    steps.push(step(
        "the description beats the path",
        Opts::default(),
        "description_required",
    ));
    steps.push(Step {
        description: Some("a picture"),
        ..step("then the path", Opts::default(), "not_a_path")
    });

    for s in steps {
        let rig = Rig::new(s.opts.clone());
        if s.mark_network {
            rig.mark_network_driven(s.pty);
        }
        if s.mark_kept {
            rig.mark_kept();
        }
        let path = if s.url_path {
            "https://example.com/pic.png".to_string()
        } else {
            rig.shot().to_string_lossy().to_string()
        };
        let mut a = json!({"path": path});
        if let Some(d) = s.description {
            a["description"] = json!(d);
        }
        if let Some(v) = s.view_id {
            a["view_id"] = json!(v);
        }
        let resp = call(&rig, &a, Some(s.pty)).await;
        assert_eq!(resp["error"], json!(s.want), "{}: {resp}", s.what);
        rig.assert_store_empty();
    }
}

// ── success ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn an_offered_picture_is_held_privately_and_the_reply_leaks_no_path() {
    let rig = Rig::open();
    let source = make::png(&make::smooth(40, 24));
    let path = rig.file(SHOT, &source);
    let before = Utc::now();
    let resp = call(
        &rig,
        &json!({
            "path": path.to_string_lossy(),
            "title": "  Quarterly\tXylo chart \n",
            "description": "Bars showing growth\r\nby Xylo region",
        }),
        Some(TAG),
    )
    .await;
    let after = Utc::now();
    assert_eq!(resp["ok"], json!(true), "{resp}");

    // C5's reply.
    let id = resp["visual_id"].as_str().unwrap().to_string();
    assert!(is_visual_id(&id), "{id}");
    assert_eq!(
        (resp["width"].as_u64(), resp["height"].as_u64()),
        (Some(40), Some(24))
    );
    assert_eq!(resp["media_type"], json!("image/png"));
    let expires: DateTime<Utc> = resp["expires_at"].as_str().unwrap().parse().unwrap();
    assert_eq!(expires.timestamp_subsec_nanos(), 0, "whole seconds");
    let offered = (expires - Duration::hours(24)).timestamp();
    assert!(
        (before.timestamp()..=after.timestamp()).contains(&offered),
        "expires_at is 24 hours after the offer: {expires} vs {before}..{after}"
    );
    assert!(
        resp["message"]
            .as_str()
            .unwrap()
            .starts_with("Offered to the operator's devices: "),
        "{resp}"
    );
    // The normalised text comes back.
    assert_eq!(resp["title"], json!("Quarterly Xylo chart"));
    assert_eq!(
        resp["description"],
        json!("Bars showing growth\nby Xylo region")
    );
    // No path, file name or folder in it.
    let text = resp.to_string();
    assert!(!text.to_lowercase().contains("zq7"), "{text}");
    assert!(
        !text.contains(rig.tmp.path().to_string_lossy().as_ref()),
        "{text}"
    );

    // The store: 0700, one 0600 picture, the encoder's bytes.
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&rig.store_dir), 0o700);
    assert_eq!(rig.store_files(), vec![format!("{id}.png")]);
    let stored = rig.store_dir.join(format!("{id}.png"));
    assert_eq!(mode(&stored), 0o600);
    let expected = {
        let _shared = ENV_SEAM.read().await;
        run_encoder(File::open(&path).unwrap()).await.unwrap()
    };
    let stored_bytes = fs::read(&stored).unwrap();
    assert_eq!(
        stored_bytes, expected.bytes,
        "what is held is what the encoder yields"
    );
    assert_eq!(resp["bytes"].as_u64(), Some(stored_bytes.len() as u64));

    // Nothing on disk names the file, its folder, or the text.
    for entry in fs::read_dir(&rig.store_dir).unwrap().flatten() {
        let bytes = fs::read(entry.path()).unwrap();
        for needle in [CANARY, "Xylo", "Quarterly", "Bars showing", "zq7"] {
            assert!(
                !bytes.windows(needle.len()).any(|w| w == needle.as_bytes()),
                "{:?} holds {needle:?}",
                entry.file_name()
            );
        }
        let tmp_path = rig.tmp.path().to_string_lossy().to_string();
        assert!(
            !bytes
                .windows(tmp_path.len())
                .any(|w| w == tmp_path.as_bytes()),
            "{:?} holds a path",
            entry.file_name()
        );
    }

    // And a Show can read it back.
    let (meta, held) = rig.store.get(&id).expect("held");
    assert_eq!(held, stored_bytes);
    assert_eq!((meta.width, meta.height, meta.tag.as_str()), (40, 24, TAG));
}

#[tokio::test]
async fn a_relative_path_is_read_from_the_working_tree_and_a_jpeg_stays_a_jpeg() {
    let rig = Rig::open();
    rig.file("shots/chart.jpg", &make::jpeg(&make::smooth(32, 16)));
    let resp = call(
        &rig,
        &json!({"path": "shots/chart.jpg", "description": "a chart"}),
        Some(TAG),
    )
    .await;
    assert_eq!(resp["ok"], json!(true), "{resp}");
    assert_eq!(resp["media_type"], json!("image/jpeg"));
    assert!(resp.get("title").is_none(), "no title was given: {resp}");
    let id = resp["visual_id"].as_str().unwrap();
    assert_eq!(rig.store_files(), vec![format!("{id}.jpg")]);
}

#[tokio::test]
async fn a_title_of_120_and_a_description_of_500_characters_are_accepted() {
    let rig = Rig::open();
    let png = rig.shot();
    let title = "ab ".repeat(39) + "abc";
    assert_eq!(title.chars().count(), 120);
    let description = "word ".repeat(99) + "xxxxx";
    assert_eq!(description.chars().count(), 500);
    let resp = call(
        &rig,
        &json!({"path": png.to_string_lossy(), "title": title, "description": description}),
        Some(TAG),
    )
    .await;
    assert_eq!(resp["ok"], json!(true), "{resp}");
}

#[tokio::test]
async fn a_picture_survives_a_restart_and_is_swept_once_expired() {
    let offset = Arc::new(AtomicI64::new(0));
    let rig = Rig::new(Opts {
        clock_offset: Some(Arc::clone(&offset)),
        ..Opts::default()
    });
    let png = rig.shot();
    let resp = call(&rig, &args(&png), Some(TAG)).await;
    assert_eq!(resp["ok"], json!(true), "{resp}");
    let id = resp["visual_id"].as_str().unwrap().to_string();

    // A restart: a new store on the same folder still has it.
    let reopened = VisualStore::open(rig.store_dir.clone());
    let (_, bytes) = reopened.get(&id).expect("survives a restart");
    assert_eq!(
        bytes,
        fs::read(rig.store_dir.join(format!("{id}.png"))).unwrap()
    );

    // 24 hours and a second later it is gone, and the sweep removes the file.
    offset.store(24 * 3600 + 1, Ordering::SeqCst);
    assert!(rig.store.get(&id).is_none(), "expired");
    rig.store.sweep();
    assert_eq!(rig.store_files(), Vec::<String>::new());
    assert!(rig.store.get(&id).is_none());
}

// ── the tool as the server presents it ───────────────────────────────────────

fn names(descriptors: &[Value]) -> Vec<String> {
    descriptors
        .iter()
        .filter_map(|d| d["name"].as_str().map(str::to_string))
        .collect()
}

#[test]
fn show_picture_is_in_the_tool_list_with_path_and_description_required() {
    let all = tool_descriptors();
    let d = all
        .iter()
        .find(|d| d["name"] == "nostromo.show_picture")
        .expect("nostromo.show_picture is listed");
    assert_eq!(d["inputSchema"]["required"], json!(["path", "description"]));
    for key in ["path", "description", "title", "view_id"] {
        assert!(d["inputSchema"]["properties"].get(key).is_some(), "{key}");
    }
    assert!(d["description"].as_str().is_some_and(|s| !s.is_empty()));
}

#[tokio::test]
async fn a_network_driven_session_is_not_offered_the_tool_and_dispatch_forbids_it() {
    let rig = Rig::open();
    let png = rig.shot();
    rig.mark_network_driven("cody-net");
    // Not listed for the steered session; listed for an ordinary one.
    let steered = names(&tool_descriptors_for(&rig.state, Some("cody-net")).await);
    assert!(
        !steered.iter().any(|n| n == "nostromo.show_picture"),
        "{steered:?}"
    );
    let plain = names(&tool_descriptors_for(&rig.state, Some(TAG)).await);
    assert!(plain.iter().any(|n| n == "nostromo.show_picture"));

    // Called anyway, it is forbidden: a tool the caller may not use, not an unknown one.
    let result = dispatch(
        "nostromo.show_picture",
        Some(&args(&png)),
        &rig.state,
        Some("cody-net"),
    )
    .await;
    assert!(matches!(result, ToolResult::Forbidden(_)));
    rig.assert_store_empty();
}

#[tokio::test]
async fn dispatch_routes_the_tool_to_its_handler() {
    // The C1 flag is false: the handler answers with its own refusal.
    let rig = Rig::new(Opts {
        primary_ready: false,
        ..Opts::default()
    });
    let png = rig.shot();
    let result = dispatch(
        "nostromo.show_picture",
        Some(&args(&png)),
        &rig.state,
        Some(TAG),
    )
    .await;
    let ToolResult::Ok(content) = result else {
        panic!("expected a tool result");
    };
    let reply: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(reply["ok"], json!(false));
    assert_eq!(reply["error"], json!("primary_not_ready"));
    rig.assert_store_empty();
}
