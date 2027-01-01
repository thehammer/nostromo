//! Session auto-start on the wire (`docs/session-autostart.md`).
//!
//! Two halves:
//!
//! * **Golden fixtures** the Mac app's decode tests read too:
//!   `tests/fixtures/session_autostart/registry-push-v2.json` (a schema-2
//!   `focus_registry_push`) and `autostart-state.json` (an array of
//!   `session_autostart_state` frames). They are the exact bytes the real
//!   serialisers produce, never edited by hand: after an intended change to the
//!   wire shape regenerate them with
//!
//!     UPDATE_GOLDEN=1 cargo test --test session_autostart_wire
//!
//!   and review the diff (the Swift side must still decode both). Every tag,
//!   folder and name in them is neutral: this repository is public.
//!
//! * **A real daemon server** over real sockets, with an `AutostartHandle`
//!   wired in: only the verified operator app's schema-2 push is written to the
//!   book; the state frame and the capability go to that app alone; the folder
//!   and the switch are shown to no other peer.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use nostromo::ipc::codec::{read_frame, write_frame};
use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::peer_verify::testing::{app_info, script_info, FakePeerVerifier};
use nostromo::ipc::peer_verify::MAC_APP_CLIENT_KIND;
use nostromo::ipc::protocol::{
    AutostartOutcome, AutostartTrigger, AutostartWaitReason, AutostartWaiting, ClientMsg,
    FocusMeta, ServerMsg, Topic, FEATURE_SESSION_AUTOSTART, PROTOCOL_VERSION,
};
use nostromo::ipc::server::Server;
use nostromo::ipc::session_autostart::{AutostartConfig, Book, BookEntry, Validator, BOOK_FILE};
use nostromo::ipc::session_autostart_runner::AutostartHandle;
use nostromo::ipc::SessionManager;
use serde::Serialize;
use serde_json::{Map, Value};
use tempfile::TempDir;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpStream, UnixStream};

// ── golden fixtures ──────────────────────────────────────────────────────────

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/session_autostart")
        .join(name)
}

fn rendered<T: Serialize>(value: &T) -> String {
    let mut text = serde_json::to_string_pretty(value).expect("serialise");
    text.push('\n');
    text
}

fn at(minute: i64) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-10T14:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
        + chrono::Duration::minutes(minute)
}

fn focus(tag: &str, name: &str, cwd: Option<&str>) -> FocusMeta {
    FocusMeta {
        tag: tag.into(),
        display_name: name.into(),
        agent_name: "cody".into(),
        project_name: None,
        org: None,
        is_built_in: false,
        session_summary: None,
        label: None,
        project_path: None,
        select_for_client: None,
        initial_model: None,
        initial_effort: None,
        no_codebase: None,
        cwd: cwd.map(str::to_owned),
        keep_running: None,
        started_from: None,
    }
}

/// A schema-2 push: a project focus with its folder, a no-codebase focus in
/// its private folder, and a focus the operator opted out.
fn registry_push() -> ClientMsg {
    let mut project = focus(
        "sample-1",
        "Sample App",
        Some("/Users/example/Code/sample-app"),
    );
    project.project_name = Some("Sample App".into());
    project.project_path = Some("/Users/example/Code/sample-app".into());

    let mut no_codebase = focus(
        "sample-2",
        "Scratch Notes",
        Some("/Users/example/.nostromo/focus-folders/sample-2"),
    );
    no_codebase.no_codebase = Some(true);

    let mut opted_out = focus(
        "sample-3",
        "Docs Site",
        Some("/Users/example/Code/docs-site"),
    );
    opted_out.keep_running = Some(false);

    ClientMsg::FocusRegistryPush {
        schema: Some(2),
        focuses: vec![project, no_codebase, opted_out],
    }
}

fn book_entry(tag: &str, keep_running: bool) -> BookEntry {
    BookEntry {
        tag: tag.into(),
        agent_name: "cody".into(),
        view_name: format!("Name of {tag}"),
        cwd: "/Users/example/Code/sample-app".into(),
        no_codebase: false,
        keep_running,
        extra: Map::new(),
    }
}

/// One entry per outcome the daemon can report, a focus held as a crash loop,
/// an opted-out one and one never attempted, in the book's real words: every
/// fact comes from the book's own recording and projection.
fn state_entries() -> Vec<nostromo::ipc::protocol::AutostartEntryState> {
    use AutostartOutcome as O;
    let mut book = Book::default();
    let mut add = |tag: &str, keep: bool| book.registry.push(book_entry(tag, keep));

    add("sample-started", true);
    add("sample-already-running", true);
    add("sample-deferred-not-ready", true);
    add("sample-deferred-low-memory", true);
    add("sample-floor", true);
    add("sample-limit", true);
    add("sample-crash-loop", true);
    add("sample-failed", true);
    add("sample-not-eligible", true);
    add("sample-opted-out", false);
    add("sample-stopped-by-user", true);
    add("sample-held", true);
    add("sample-swept", true);
    add("sample-waiting-low-memory", true);
    add("sample-waiting-limit", true);
    add("sample-never-attempted", true);

    book.record_started("sample-started", AutostartTrigger::Boot, at(0));
    for (minute, (tag, outcome)) in [
        ("sample-already-running", O::AlreadyRunning),
        ("sample-deferred-not-ready", O::DeferredNotReady),
        ("sample-deferred-low-memory", O::DeferredLowMemory),
        ("sample-floor", O::Floor),
        ("sample-limit", O::Limit),
        ("sample-crash-loop", O::CrashLoop),
        ("sample-not-eligible", O::NotEligible),
        ("sample-opted-out", O::OptedOut),
        ("sample-stopped-by-user", O::StoppedByUser),
    ]
    .into_iter()
    .enumerate()
    {
        book.record_outcome(
            tag,
            AutostartTrigger::Notice,
            outcome,
            at(minute as i64 + 1),
        );
    }
    // A failed start (one in a row), and a focus held after three.
    book.record_started("sample-failed", AutostartTrigger::Notice, at(2));
    book.record_failure("sample-failed", None, at(3));
    book.record_started("sample-held", AutostartTrigger::Boot, at(4));
    for minute in 5..8 {
        book.record_failure("sample-held", None, at(minute));
    }
    // Found by the sweep and started.
    book.record_started("sample-swept", AutostartTrigger::Sweep, at(8));
    // Queued, never attempted: the runner says why each waits.
    let mut states = book.entry_states();
    for (tag, why) in [
        ("sample-waiting-low-memory", AutostartWaitReason::LowMemory),
        ("sample-waiting-limit", AutostartWaitReason::Limit),
    ] {
        states.iter_mut().find(|e| e.tag == tag).unwrap().waiting = Some(why);
    }
    states
}

/// One frame per reason a start waits, the first with every entry, and one
/// with nothing waiting.
fn state_frames() -> Vec<ServerMsg> {
    let all = state_entries();
    let few = vec![all[0].clone(), all.last().unwrap().clone()];
    let frame =
        |waiting: Option<(u32, AutostartWaitReason)>, entries| ServerMsg::SessionAutostartState {
            max: 30,
            stagger_secs: 3,
            waiting: waiting.map(|(count, reason)| AutostartWaiting { count, reason }),
            entries,
        };
    vec![
        frame(Some((3, AutostartWaitReason::LowMemory)), all),
        frame(Some((2, AutostartWaitReason::Limit)), few.clone()),
        frame(Some((5, AutostartWaitReason::Staggering)), few.clone()),
        frame(Some((1, AutostartWaitReason::NotReady)), few.clone()),
        frame(None, few),
    ]
}

fn check_golden(name: &str, want: &str) {
    let path = fixture_path(name);
    if std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, want).unwrap_or_else(|e| panic!("write {path:?}: {e}"));
        return;
    }
    let have = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{name} is missing ({e}); generate it with \
             UPDATE_GOLDEN=1 cargo test --test session_autostart_wire"
        )
    });
    assert!(
        have == want,
        "{name} no longer matches what the daemon serialises. If the wire change is intended, \
         regenerate with UPDATE_GOLDEN=1 cargo test --test session_autostart_wire and check the \
         Swift decode tests still pass.\n--- committed ({} bytes) vs produced ({} bytes)",
        have.len(),
        want.len()
    );
}

fn golden_text(name: &str) -> String {
    std::fs::read_to_string(fixture_path(name))
        .unwrap_or_else(|e| panic!("{name} is missing ({e}); regenerate with UPDATE_GOLDEN=1"))
}

#[test]
fn the_registry_push_fixture_matches_what_the_daemon_serialises() {
    check_golden("registry-push-v2.json", &rendered(&registry_push()));
}

#[test]
fn the_state_fixture_matches_what_the_daemon_serialises() {
    check_golden("autostart-state.json", &rendered(&state_frames()));
}

#[test]
fn the_registry_push_fixture_decodes_to_a_schema_2_push_of_the_three_kinds_of_focus() {
    let text = golden_text("registry-push-v2.json");
    let ClientMsg::FocusRegistryPush { schema, focuses } =
        serde_json::from_str(&text).expect("the fixture decodes")
    else {
        panic!("not a registry push");
    };
    assert_eq!(schema, Some(2));
    assert_eq!(focuses.len(), 3);
    assert!(focuses[0].cwd.is_some() && focuses[0].no_codebase.is_none());
    assert!(focuses[1].cwd.is_some() && focuses[1].no_codebase == Some(true));
    assert_eq!(focuses[2].keep_running, Some(false));
    assert_eq!(
        rendered(&serde_json::from_str::<ClientMsg>(&text).unwrap()),
        text,
        "re-encodes identically"
    );
}

#[test]
fn the_state_fixture_decodes_and_covers_every_outcome_hold_and_waiting_reason() {
    let text = golden_text("autostart-state.json");
    let frames: Vec<ServerMsg> = serde_json::from_str(&text).expect("the fixture decodes");
    assert_eq!(rendered(&frames), text, "re-encodes identically");

    let mut outcomes = Vec::new();
    let mut reasons = Vec::new();
    let mut held = 0;
    let mut never_attempted = 0;
    let mut with_nothing_waiting = 0;
    for f in &frames {
        let ServerMsg::SessionAutostartState {
            waiting, entries, ..
        } = f
        else {
            panic!("not a state frame: {f:?}");
        };
        match waiting {
            Some(w) => reasons.push(w.reason),
            None => with_nothing_waiting += 1,
        }
        for e in entries {
            outcomes.extend(e.last_outcome);
            held += usize::from(e.held.is_some());
            never_attempted += usize::from(e.last_outcome.is_none() && e.failures == 0);
        }
    }
    for want in [
        AutostartOutcome::Started,
        AutostartOutcome::AlreadyRunning,
        AutostartOutcome::DeferredNotReady,
        AutostartOutcome::DeferredLowMemory,
        AutostartOutcome::Floor,
        AutostartOutcome::Limit,
        AutostartOutcome::CrashLoop,
        AutostartOutcome::Failed,
        AutostartOutcome::NotEligible,
        AutostartOutcome::OptedOut,
        AutostartOutcome::StoppedByUser,
    ] {
        assert!(outcomes.contains(&want), "no entry with outcome {want:?}");
    }
    for want in [
        AutostartWaitReason::LowMemory,
        AutostartWaitReason::Limit,
        AutostartWaitReason::Staggering,
        AutostartWaitReason::NotReady,
    ] {
        assert!(reasons.contains(&want), "no frame waiting for {want:?}");
    }
    assert!(held >= 1, "a held crash-loop entry");
    assert!(never_attempted >= 1, "a never-attempted entry");
    assert_eq!(with_nothing_waiting, 1, "a frame with nothing waiting");
}

#[test]
fn the_fixtures_carry_neutral_names_and_no_real_paths_or_hosts() {
    for name in ["registry-push-v2.json", "autostart-state.json"] {
        let text = golden_text(name);
        let value: Value = serde_json::from_str(&text).unwrap();
        let mut strings = Vec::new();
        collect_strings(&value, &mut strings);
        for s in strings {
            if s.starts_with('/') {
                assert!(
                    s.starts_with("/Users/example/"),
                    "{name}: a path that is not the neutral example: {s}"
                );
            }
            let lower = s.to_lowercase();
            for banned in ["/tmp", "/var/", "/home/", "carefeed", ".local", "hammer"] {
                assert!(!lower.contains(banned), "{name}: {s} mentions {banned}");
            }
        }
    }
}

fn collect_strings(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(a) => a.iter().for_each(|c| collect_strings(c, out)),
        Value::Object(o) => o.values().for_each(|c| collect_strings(c, out)),
        _ => {}
    }
}

// ── a real daemon server with the auto-start wired in ───────────────────────

fn isolate_home() {
    static HOME: OnceLock<TempDir> = OnceLock::new();
    HOME.get_or_init(|| {
        let dir = TempDir::new().expect("tempdir for $HOME");
        std::fs::create_dir_all(dir.path().join(".nostromo")).unwrap();
        std::env::set_var("HOME", dir.path());
        dir
    });
}

struct Env {
    _server: Server,
    socket_path: PathBuf,
    tcp_port: u16,
    handle: Arc<AutostartHandle>,
    book_path: PathBuf,
    tmp: TempDir,
    _input: nostromo::ipc::session_autostart_runner::RunnerInput,
}

/// A daemon whose n-th Unix connection is `script[n]`. No runner is attached:
/// nothing here starts a session; what is observed is the book and the wire.
async fn env(script: Vec<Option<nostromo::ipc::peer_verify::PeerInfo>>) -> Env {
    isolate_home();
    let tmp = TempDir::new().expect("tempdir");
    let socket_path = tmp.path().join("test.sock");
    let session_mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
        tmp.path().join("sessions.json"),
    )));
    let decisions = Arc::new(Mutex::new(DecisionRegistry::new()));

    let book_path = tmp.path().join("nostromo").join(BOOK_FILE);
    let (handle, input) = AutostartHandle::new(
        book_path.clone(),
        Validator {
            agent_exists: Arc::new(|name| name == "cody"),
        },
        AutostartConfig::default(),
    );
    session_mgr
        .lock()
        .unwrap()
        .configure_autostart(Arc::clone(&handle));

    let server = Server::bind(
        &socket_path,
        Arc::clone(&session_mgr),
        tmp.path().join("perri-state"),
        Arc::clone(&decisions),
        Arc::new(FakePeerVerifier::scripted(script, None)),
        false,
        nostromo::terminal::TerminalManager::in_memory(),
    )
    .expect("bind unix socket");
    let tcp_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind tcp listener");
    let tcp_port = tcp_listener.local_addr().unwrap().port();
    server.bind_tcp(
        tcp_listener,
        Arc::clone(&session_mgr),
        tmp.path().join("perri-state"),
        Arc::clone(&decisions),
    );

    Env {
        _server: server,
        socket_path,
        tcp_port,
        handle,
        book_path,
        tmp,
        _input: input,
    }
}

impl Env {
    fn folder(&self, name: &str) -> String {
        let p = self.tmp.path().join("work").join(name);
        std::fs::create_dir_all(&p).unwrap();
        p.to_string_lossy().into_owned()
    }

    fn focus(&self, tag: &str) -> FocusMeta {
        let mut f = focus(tag, &format!("Name of {tag}"), Some(&self.folder(tag)));
        f.keep_running = Some(true);
        f
    }

    fn book_tags(&self) -> Vec<String> {
        Book::load(
            &self.book_path,
            &Validator {
                agent_exists: Arc::new(|name| name == "cody"),
            },
        )
        .registry
        .into_iter()
        .map(|e| e.tag)
        .collect()
    }
}

async fn send<S: AsyncWrite + Unpin>(stream: &mut S, msg: &ClientMsg) {
    write_frame(stream, &serde_json::to_vec(msg).unwrap())
        .await
        .expect("write frame");
}

async fn recv<S: AsyncRead + Unpin>(stream: &mut S) -> ServerMsg {
    let bytes = tokio::time::timeout(Duration::from_secs(5), read_frame(stream))
        .await
        .expect("timed out waiting for a server frame")
        .expect("read frame");
    serde_json::from_slice(&bytes).unwrap()
}

async fn recv_until<S: AsyncRead + Unpin>(
    stream: &mut S,
    mut done: impl FnMut(&ServerMsg) -> bool,
) -> Vec<ServerMsg> {
    let mut frames = Vec::new();
    loop {
        let msg = recv(stream).await;
        let stop = done(&msg);
        frames.push(msg);
        if stop {
            return frames;
        }
    }
}

/// What a connection learned on connecting.
struct Connected<S> {
    stream: S,
    features: Vec<String>,
    /// Everything sent between `Subscribe` and the `Pong`.
    replay: Vec<ServerMsg>,
}

/// Hello (claiming to be the Mac app, as any process may) -> Welcome ->
/// Subscribe to everything -> synced.
async fn handshake<S: AsyncRead + AsyncWrite + Unpin>(mut stream: S) -> Connected<S> {
    send(
        &mut stream,
        &ClientMsg::Hello {
            capabilities: Vec::new(),
            client_id: "session-autostart-it".into(),
            protocol_version: PROTOCOL_VERSION,
            client_kind: Some(MAC_APP_CLIENT_KIND.into()),
            client_build: None,
            role: None,
        },
    )
    .await;
    let features = match recv(&mut stream).await {
        ServerMsg::Welcome { features, .. } => features,
        other => panic!("expected Welcome, got {other:?}"),
    };
    send(
        &mut stream,
        &ClientMsg::Subscribe {
            topics: Vec::<Topic>::new(),
            renders_decisions: false,
            renders_approvals: false,
            capabilities: vec![],
            operator_nonce: None,
            resume: Default::default(),
            seq_epoch: None,
        },
    )
    .await;
    let replay = sync(&mut stream).await;
    Connected {
        stream,
        features,
        replay,
    }
}

async fn sync<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S) -> Vec<ServerMsg> {
    send(stream, &ClientMsg::Ping).await;
    let mut frames = recv_until(stream, |m| matches!(m, ServerMsg::Pong)).await;
    frames.pop();
    frames
}

async fn unix(env: &Env) -> Connected<UnixStream> {
    handshake(
        UnixStream::connect(&env.socket_path)
            .await
            .expect("unix connect"),
    )
    .await
}

async fn tcp(env: &Env) -> Connected<TcpStream> {
    handshake(
        TcpStream::connect(("127.0.0.1", env.tcp_port))
            .await
            .expect("tcp connect"),
    )
    .await
}

async fn push<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    schema: Option<u32>,
    focuses: Vec<FocusMeta>,
) {
    send(stream, &ClientMsg::FocusRegistryPush { schema, focuses }).await;
    sync(stream).await;
}

/// The focus list this connection is shown.
async fn focus_list<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S) -> Vec<FocusMeta> {
    send(stream, &ClientMsg::FocusList { host: None }).await;
    let frames = recv_until(stream, |m| matches!(m, ServerMsg::FocusListResp { .. })).await;
    match frames.into_iter().last() {
        Some(ServerMsg::FocusListResp { focuses, .. }) => focuses,
        other => panic!("{other:?}"),
    }
}

fn is_state(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::SessionAutostartState { .. })
}

fn tags_of(focuses: &[FocusMeta]) -> Vec<&str> {
    focuses.iter().map(|f| f.tag.as_str()).collect()
}

// ── who is told ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_operator_app_is_told_the_daemon_keeps_sessions_running_and_is_sent_the_state() {
    let env = env(vec![Some(app_info())]).await;
    env.handle.on_registry_push(true, &[env.focus("one")], &[]);

    let app = unix(&env).await;

    assert!(
        app.features.iter().any(|f| f == FEATURE_SESSION_AUTOSTART),
        "{:?}",
        app.features
    );
    let states: Vec<&ServerMsg> = app.replay.iter().filter(|m| is_state(m)).collect();
    assert_eq!(states.len(), 1, "one state frame after the welcome");
    assert_eq!(
        serde_json::to_value(states[0]).unwrap(),
        serde_json::to_value(env.handle.state_msg()).unwrap()
    );
    match states[0] {
        ServerMsg::SessionAutostartState {
            max,
            stagger_secs,
            entries,
            ..
        } => {
            assert_eq!((*max, *stagger_secs), (30, 3));
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].tag, "one");
        }
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn another_local_process_is_not_told_the_capability_and_gets_no_state_frame() {
    // A process that lies in its Hello (it claims to be the app) is still
    // not the verified app.
    let env = env(vec![Some(script_info())]).await;
    env.handle.on_registry_push(true, &[env.focus("one")], &[]);

    let script = unix(&env).await;

    assert!(
        !script
            .features
            .iter()
            .any(|f| f == FEATURE_SESSION_AUTOSTART),
        "{:?}",
        script.features
    );
    assert!(!script.replay.iter().any(is_state), "{:?}", script.replay);
}

#[tokio::test]
async fn a_network_peer_is_not_told_the_capability_and_gets_no_state_frame() {
    let env = env(vec![]).await;
    env.handle.on_registry_push(true, &[env.focus("one")], &[]);

    let mut net = tcp(&env).await;

    assert!(!net.features.iter().any(|f| f == FEATURE_SESSION_AUTOSTART));
    assert!(!net.replay.iter().any(is_state));
    // Nor later.
    let later = sync(&mut net.stream).await;
    assert!(!later.iter().any(is_state));
}

// ── what is written to the book ──────────────────────────────────────────────

#[tokio::test]
async fn a_schema_2_push_from_the_operator_app_reaches_the_registry_and_the_book() {
    let env = env(vec![Some(app_info())]).await;
    let mut app = unix(&env).await;

    push(
        &mut app.stream,
        Some(2),
        vec![env.focus("one"), env.focus("two")],
    )
    .await;

    assert_eq!(env.book_tags(), ["one", "two"], "the book file");
    assert_eq!(
        tags_of(&focus_list(&mut app.stream).await),
        ["one", "two"],
        "the in-memory registry"
    );
    let list = focus_list(&mut app.stream).await;
    assert_eq!(list[0].cwd.as_deref(), Some(env.folder("one").as_str()));
    assert_eq!(list[0].keep_running, Some(true));
}

#[tokio::test]
async fn a_schema_2_push_from_another_local_process_changes_only_the_in_memory_registry() {
    let env = env(vec![Some(script_info())]).await;
    let mut script = unix(&env).await;

    push(&mut script.stream, Some(2), vec![env.focus("intruder")]).await;

    assert_eq!(
        tags_of(&focus_list(&mut script.stream).await),
        ["intruder"],
        "the in-memory registry is exactly what it was before this feature"
    );
    assert!(!env.book_path.exists(), "the book file was not written");
    assert!(env.handle.book().registry.is_empty());
    assert!(env.book_tags().is_empty());
}

#[tokio::test]
async fn a_push_from_the_operator_app_without_schema_2_changes_only_the_in_memory_registry() {
    let env = env(vec![Some(app_info())]).await;
    let mut app = unix(&env).await;

    push(&mut app.stream, None, vec![env.focus("old-app-focus")]).await;

    assert_eq!(
        tags_of(&focus_list(&mut app.stream).await),
        ["old-app-focus"]
    );
    assert!(!env.book_path.exists(), "an older app adds nothing");
    assert!(env.handle.book().registry.is_empty());
}

#[tokio::test]
async fn an_older_apps_push_keeps_what_the_book_has_and_adds_nothing() {
    let env = env(vec![Some(app_info()), Some(app_info())]).await;
    let mut new_app = unix(&env).await;
    push(&mut new_app.stream, Some(2), vec![env.focus("one")]).await;
    let before = std::fs::read(&env.book_path).unwrap();

    let mut old_app = unix(&env).await;
    let mut changed = env.focus("one");
    changed.cwd = Some(env.folder("somewhere-else"));
    push(
        &mut old_app.stream,
        None,
        vec![changed, env.focus("brand-new")],
    )
    .await;

    assert_eq!(
        std::fs::read(&env.book_path).unwrap(),
        before,
        "the file is unchanged, byte for byte"
    );
    assert_eq!(env.book_tags(), ["one"]);
}

#[tokio::test]
async fn a_focus_missing_from_two_pushes_leaves_the_book_whichever_peer_pushed() {
    let env = env(vec![Some(app_info()), Some(script_info())]).await;
    let mut app = unix(&env).await;
    let mut script = unix(&env).await;
    push(
        &mut app.stream,
        Some(2),
        vec![env.focus("stays"), env.focus("closes")],
    )
    .await;
    assert_eq!(env.book_tags(), ["stays", "closes"]);

    // Two pushes in a row without it: once is not enough.
    push(&mut app.stream, Some(2), vec![env.focus("stays")]).await;
    assert_eq!(env.book_tags(), ["stays", "closes"]);
    // The second comes from a process that is not the app: the departure still
    // counts (it is what the registry already did), and it only removes.
    push(&mut script.stream, Some(2), vec![env.focus("stays")]).await;

    assert_eq!(env.book_tags(), ["stays"]);
}

#[tokio::test]
async fn the_folder_and_the_switch_the_app_pushed_are_shown_to_the_app_alone() {
    let env = env(vec![Some(app_info()), Some(script_info())]).await;
    let mut app = unix(&env).await;
    let mut script = unix(&env).await;
    let mut net = tcp(&env).await;

    let mut opted_out = env.focus("one");
    opted_out.keep_running = Some(false);
    push(&mut app.stream, Some(2), vec![opted_out]).await;

    let seen_by_app = focus_list(&mut app.stream).await;
    assert_eq!(
        seen_by_app[0].cwd.as_deref(),
        Some(env.folder("one").as_str())
    );
    assert_eq!(seen_by_app[0].keep_running, Some(false));

    for (who, list) in [
        (
            "another local process",
            focus_list(&mut script.stream).await,
        ),
        ("a network peer", focus_list(&mut net.stream).await),
    ] {
        assert_eq!(tags_of(&list), ["one"], "{who} is shown the focus");
        assert_eq!(list[0].cwd, None, "{who}: no folder");
        assert_eq!(list[0].keep_running, None, "{who}: no switch");
    }
}

#[tokio::test]
async fn nothing_the_app_pushed_reaches_another_peers_live_registry_updates_with_a_folder() {
    let env = env(vec![Some(app_info()), Some(script_info())]).await;
    let mut app = unix(&env).await;
    let mut script = unix(&env).await;
    let mut net = tcp(&env).await;

    send(
        &mut app.stream,
        &ClientMsg::FocusRegistryPush {
            schema: Some(2),
            focuses: vec![env.focus("one")],
        },
    )
    .await;

    for (who, stream_frames) in [
        (
            "another local process",
            recv_until(&mut script.stream, |m| {
                matches!(m, ServerMsg::FocusRegistryUpdated { .. })
            })
            .await,
        ),
        (
            "a network peer",
            recv_until(&mut net.stream, |m| {
                matches!(m, ServerMsg::FocusRegistryUpdated { .. })
            })
            .await,
        ),
    ] {
        let text = serde_json::to_string(&stream_frames).unwrap();
        assert!(!text.contains("\"cwd\""), "{who}: {text}");
        assert!(!text.contains("keep_running"), "{who}: {text}");
        assert!(
            !text.contains(&env.folder("one")),
            "{who}: the folder leaked"
        );
    }
}
