//! Send to agent for a Stand-up report item (daemon side): the preview the
//! sheet is pre-filled with and what pressing Start does, for item ids of the
//! form `standup:<YYYY-MM-DD>:<item id>`.
//!
//! The daemon owns the truth: the day is re-read from the report folder on
//! every preview and every send, and nothing the client says about the item's
//! text reaches the agent. The preview `context` is the item as plain text
//! (unfenced, like any other work item); the focus or the job fences it.
//!
//! Hermetic: a temp report folder under a temp dir, a fake `claude`, a fake
//! `mother`. Everything process-global (CLAUDE_BIN, MOTHER_BIN, the ledger, the
//! installed work and stand-up services) runs under one lock.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use nostromo::data::authored_prs::TokioClock;
use nostromo::data::standup::day_facts::UnknownDayFacts;
use nostromo::data::standup::wire::{Item, Section};
use nostromo::data::standup::{
    install_standup_service, item_plain_text, reset_for_test as reset_standup, spawn,
    standup_service, StandupDeps, StandupHandle,
};
use nostromo::data::teri_todos::TeriTodosSnapshot;
use nostromo::data::work::credentials::JiraSite;
use nostromo::data::work::hub::{HubDeps, WorkHub};
use nostromo::data::work::sent::{install_ledger, SentLedger};
use nostromo::data::work::service::{install_work_service, reset_for_test as reset_work};
use nostromo::data::work::{
    SendOutcome, SendPreview, SendRequest, WorkError, WorkResult, WorkService,
};
use nostromo::ipc::codec::{read_frame, write_frame};
use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::peer_verify::{testing::FakePeerVerifier, MAC_APP_CLIENT_KIND};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg, Topic, PROTOCOL_VERSION};
use nostromo::ipc::server::Server;
use nostromo::ipc::session_manager::CLAUDE_BIN_ENV;
use nostromo::ipc::SessionManager;
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpStream, UnixStream};
use tokio::sync::{broadcast, watch};

#[allow(dead_code)]
#[path = "support/message_fence.rs"]
mod message_fence;

const DEFAULT_INSTRUCTION: &str = "Propose an approach before changing anything.";
const DAY: &str = "2026-12-02";
const MARKER: &str = "SUMARK-6612";

// ── fixtures ──────────────────────────────────────────────────────────────────

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/standup")
}

fn report_bytes(file: &str) -> Vec<u8> {
    std::fs::read(fixtures().join("reports").join(file)).unwrap_or_else(|e| panic!("{file}: {e}"))
}

fn expected_copy(item: &str) -> String {
    std::fs::read_to_string(fixtures().join("copy").join(format!("item-{item}.txt")))
        .unwrap_or_else(|e| panic!("copy fixture for {item}: {e}"))
}

/// The id Send to agent uses for a report item of `DAY`.
fn sid(item: &str) -> String {
    format!("standup:{DAY}:{item}")
}

// F1 items: a ticket with nested details; a PR-only item; a flagged item with related tickets.
const WITH_DETAILS: &str = "rm-1244";
const PR_ONLY: &str = "p-1";
const FLAGGED: &str = "rm-1221";
const NO_TICKET: &str = "nt-1";

// ── fake claude and mother ────────────────────────────────────────────────────

const FAKE_CLAUDE_SCRIPT: &str = r#"#!/bin/sh
agent=""
while [ $# -gt 0 ]; do
  if [ "$1" = "--agent" ]; then agent="$2"; fi
  shift
done
alog="@LOGDIR@/agent.$agent.stdin"
echo START >> "$alog"
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"duration_ms":5,"total_cost_usd":0.01}'
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$alog"
  printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"duration_ms":5,"total_cost_usd":0.01}'
done
"#;

const FAKE_MOTHER: &str = r#"#!/bin/sh
here="$(dirname "$0")"
printf '%s\n' "$*" >> "$here/argv.log"
n=$(wc -l < "$here/argv.log" | tr -d ' ')
sub="$1"
[ $# -gt 0 ] && shift
case "$sub" in
  add)
    plan=""
    while [ $# -gt 0 ]; do
      case "$1" in
        --plan-file) plan="$2"; shift ;;
        --repo|--branch|--repo-path|--base|--max-cost|--depends-on|--title|--format|--label) shift ;;
        *) echo "add: unknown flag: $1" >&2; exit 2 ;;
      esac
      shift
    done
    if [ -n "$plan" ] && [ -f "$plan" ]; then
      mkdir -p "$here/plans"
      cp "$plan" "$here/plans/$n.md"
    fi
    echo "abc123"
    printf '[{"id":"abc123","state":"queued"}]' > "$here/list.json" ;;
  list)
    if [ -e "$here/list.json" ]; then cat "$here/list.json"; else echo "[]"; fi ;;
  *) echo "mother: unknown command: $sub" >&2; exit 2 ;;
esac
exit 0
"#;

static FAKE_CLAUDE_DIR: OnceLock<PathBuf> = OnceLock::new();

fn install_fake_claude() {
    FAKE_CLAUDE_DIR.get_or_init(|| {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "nostromo-fake-claude-standupsend-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("fake claude dir");
        let script = dir.join("claude");
        std::fs::write(
            &script,
            FAKE_CLAUDE_SCRIPT.replace("@LOGDIR@", dir.to_str().expect("utf8 temp dir")),
        )
        .expect("write fake claude");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        std::env::set_var(CLAUDE_BIN_ENV, &script);
        dir
    });
}

/// What the fake claude started with `--agent <agent>` has received, oldest first.
fn agent_messages(agent: &str) -> Vec<String> {
    let dir = FAKE_CLAUDE_DIR.get().expect("install_fake_claude ran");
    let log = std::fs::read_to_string(dir.join(format!("agent.{agent}.stdin"))).unwrap_or_default();
    log.lines()
        .filter(|l| *l != "START")
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| v["message"]["content"].as_str().map(str::to_owned))
        .collect()
}

async fn first_agent_message(agent: &str) -> String {
    for _ in 0..800 {
        if let Some(m) = agent_messages(agent).into_iter().next() {
            return m;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("fake claude `--agent {agent}` never received a message");
}

fn agent_ever_started(agent: &str) -> bool {
    let dir = FAKE_CLAUDE_DIR.get().expect("install_fake_claude ran");
    dir.join(format!("agent.{agent}.stdin")).exists()
}

// ── log capture ───────────────────────────────────────────────────────────────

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

/// Every `tracing` event of this process, every level, into a buffer. Once per process.
fn install_log_capture() {
    LOGS.get_or_init(|| {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .without_time()
            .with_writer(Sink(Arc::clone(&buf)))
            .finish();
        let _ = tracing::subscriber::set_global_default(subscriber);
        buf
    });
}

fn captured_logs() -> String {
    let buf = LOGS.get().expect("install_log_capture ran");
    String::from_utf8_lossy(&buf.lock().unwrap()).into_owned()
}

// ── harness ───────────────────────────────────────────────────────────────────

/// Serializes every test: env vars, the ledger and the installed services are process-global.
static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Rig {
    _guard: tokio::sync::MutexGuard<'static, ()>,
    dir: tempfile::TempDir,
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    code: PathBuf,
    /// `<tmp>/standup-reports`.
    reports: PathBuf,
    standup: StandupHandle,
    sessions: Arc<Mutex<SessionManager>>,
    hub: Arc<WorkHub>,
    rx: broadcast::Receiver<ServerMsg>,
    _todos_tx: watch::Sender<Option<TeriTodosSnapshot>>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .kill_all_on_shutdown();
        reset_standup();
        reset_work();
        for (key, prev) in self.saved.drain(..).rev() {
            match prev {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
    }
}

fn git(dir: &Path, args: &[&str]) {
    let mut cmd = std::process::Command::new("git");
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_NAMESPACE",
    ] {
        cmd.env_remove(var);
    }
    let out = cmd.arg("-C").arg(dir).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

impl Rig {
    /// A hub with a standup service over an empty report folder.
    async fn new() -> Rig {
        let guard = ENV_LOCK.lock().await;
        install_fake_claude();
        install_log_capture();
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let code = base.join("code");
        std::fs::create_dir_all(&code).unwrap();

        let mother_dir = base.join("fake-mother");
        std::fs::create_dir_all(&mother_dir).unwrap();
        let mother = mother_dir.join("mother");
        std::fs::write(&mother, FAKE_MOTHER).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&mother, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let teri = base.join("teri");
        let mut saved = Vec::new();
        for (key, value) in [
            ("MOTHER_BIN", mother.as_os_str()),
            ("NOSTROMO_TERI_DIR", teri.as_os_str()),
        ] {
            saved.push((key, std::env::var_os(key)));
            std::env::set_var(key, value);
        }

        let alpha = code.join("alpha");
        std::fs::create_dir_all(&alpha).unwrap();
        git(&alpha, &["init", "-q"]);
        git(
            &alpha,
            &[
                "remote",
                "add",
                "origin",
                "git@github.com:carefeed/portal.git",
            ],
        );

        install_ledger(Arc::new(SentLedger::new(teri.join("sent.json"))));
        let sessions = Arc::new(Mutex::new(SessionManager::with_store_path(
            base.join("sessions.json"),
        )));

        let reports = base.join("standup-reports");
        std::fs::create_dir_all(&reports).unwrap();
        let (stx, _srx) = broadcast::channel(256);
        let standup = spawn(StandupDeps {
            dir: reports.clone(),
            broadcast_tx: stx,
            republish_rx: None,
            jira_site: JiraSite::new(
                Some("example.atlassian.net".into()),
                base.join("no-credentials.env"),
            ),
            facts: Arc::new(UnknownDayFacts),
            clock: Arc::new(TokioClock::new(
                chrono::DateTime::parse_from_rfc3339("2026-12-02T15:50:00Z")
                    .unwrap()
                    .with_timezone(&chrono::Utc),
            )),
            debounce: Some(Duration::from_millis(40)),
        });
        install_standup_service(standup.clone());

        let (btx, rx) = broadcast::channel(4096);
        let (ttx, trx) = watch::channel(Some(TeriTodosSnapshot::default()));
        let hub = WorkHub::spawn(HubDeps {
            session_mgr: Some(Arc::clone(&sessions)),
            repo_docs_root: Some(code.clone()),
            jira_site: JiraSite::new(None, base.join("no-such.env")),
            ..HubDeps::new(btx, trx)
        });

        Rig {
            _guard: guard,
            dir,
            saved,
            code,
            reports,
            standup,
            sessions,
            hub,
            rx,
            _todos_tx: ttx,
        }
    }

    /// The rig with `file` from the shared fixtures installed as `DAY`'s report.
    async fn with_report(file: &str) -> Rig {
        let rig = Rig::new().await;
        rig.install(file);
        rig
    }

    fn install(&self, file: &str) {
        self.put(&format!("{DAY}.json"), &report_bytes(file));
    }

    fn put(&self, name: &str, bytes: &[u8]) {
        std::fs::write(self.reports.join(name), bytes).unwrap();
    }

    fn remove_day(&self) {
        let p = self.reports.join(format!("{DAY}.json"));
        let _ = std::fs::remove_file(p);
    }

    fn alpha(&self) -> PathBuf {
        self.code.join("alpha")
    }

    fn mother_dir(&self) -> PathBuf {
        self.dir.path().join("fake-mother")
    }

    fn mother_adds(&self) -> Vec<String> {
        std::fs::read_to_string(self.mother_dir().join("argv.log"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with("add "))
            .map(str::to_owned)
            .collect()
    }

    fn mother_plans(&self) -> Vec<String> {
        let Ok(rd) = std::fs::read_dir(self.mother_dir().join("plans")) else {
            return vec![];
        };
        let mut files: Vec<PathBuf> = rd.map(|e| e.unwrap().path()).collect();
        files.sort();
        files
            .into_iter()
            .map(|f| std::fs::read_to_string(f).unwrap())
            .collect()
    }

    async fn preview(&self, id: &str) -> SendPreview {
        self.hub
            .send_preview(id)
            .await
            .unwrap_or_else(|e| panic!("preview of {id} failed: {e:?}"))
    }

    async fn send(&self, req: SendRequest) -> Result<SendOutcome, WorkError> {
        self.hub.send(req).await
    }

    fn frames(&mut self) -> Vec<ServerMsg> {
        let mut out = Vec::new();
        loop {
            match self.rx.try_recv() {
                Ok(m) => out.push(m),
                Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(_) => return out,
            }
        }
    }

    fn created_focuses(&mut self) -> usize {
        self.frames()
            .iter()
            .filter(|m| matches!(m, ServerMsg::FocusCreated { .. }))
            .count()
    }

    fn is_sensitive(&self, tag: &str) -> bool {
        self.sessions
            .lock()
            .unwrap()
            .sensitive_tags()
            .tag_is_sensitive(tag)
    }
}

fn send_req(
    item_id: &str,
    destination: &str,
    agent: &str,
    cwd: Option<&Path>,
    instruction: &str,
) -> SendRequest {
    SendRequest {
        request_id: String::new(),
        item_id: item_id.into(),
        destination: destination.into(),
        agent: agent.into(),
        working_directory: cwd.map(|p| p.to_string_lossy().into_owned()),
        label: "Label".into(),
        instruction: instruction.into(),
        allow_duplicate: false,
        client_id: Some("mac-1".into()),
    }
}

fn find_item<'a>(sections: &'a [Section], id: &str) -> Option<&'a Item> {
    sections.iter().find_map(|s| {
        s.items
            .iter()
            .find(|i| i.id == id)
            .or_else(|| find_item(&s.sections, id))
    })
}

fn is_unknown_item<T: std::fmt::Debug>(r: &Result<T, WorkError>) -> bool {
    matches!(r, Err(e) if e.code == "unknown_item")
}

// ═════════════════════════════════════════════════════════════════════════════
// SS-1: the preview
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_ticketed_item_previews_with_its_key_as_label_and_its_text_as_context() {
    let rig = Rig::with_report("f01-teri-structure.json").await;
    let p = rig.preview(&sid(WITH_DETAILS)).await;

    assert_eq!(p.item_id, sid(WITH_DETAILS));
    assert_eq!(p.agent, "claudia");
    assert_eq!(p.label, "RM-1244");
    assert_eq!(p.working_directory, None);
    assert_eq!(p.instruction, DEFAULT_INSTRUCTION);
    assert!(p.existing.is_empty(), "{:?}", p.existing);

    let ctx = &p.context;
    for needle in [
        "Synthetic: retry the partner fetch with backoff and surface the last error.",
        "RM-1244 · In Review",
        "\n- Cause: The reconciliation treated a hospital-side drop as a lost referral.",
        "\n  - Evidence: Three referrals in the sample",
        "\n    - Fix: Keep the accepted state and add a note.",
        "\n      - Next: Backfill the affected referrals once the change ships.",
        "\n- Decision: Ship behind the existing reconciliation flag.",
    ] {
        assert!(ctx.contains(needle), "missing {needle:?} in:\n{ctx}");
    }
    assert!(
        !ctx.contains("<<<UNTRUSTED") && !ctx.contains("UNTRUSTED-"),
        "the preview context is not fenced:\n{ctx}"
    );
    assert!(
        !ctx.contains(DEFAULT_INSTRUCTION),
        "the instruction is not part of the material:\n{ctx}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_item_without_a_ticket_is_labelled_with_its_headline_cut_to_32_and_shows_its_pr() {
    let rig = Rig::with_report("f01-teri-structure.json").await;
    let p = rig.preview(&sid(NO_TICKET)).await;

    let headline = "Synthetic: tidied the staging seed script; no ticket yet.";
    let expected: String = headline
        .chars()
        .take(31)
        .chain(std::iter::once('…'))
        .collect();
    assert_eq!(p.label, expected);
    assert_eq!(p.label.chars().count(), 32);
    assert_eq!(p.agent, "claudia");
    assert_eq!(p.working_directory, None);
    assert!(p.context.contains(headline), "{}", p.context);
    assert!(
        p.context.contains("referral-monitor#923"),
        "the PR label is in the material:\n{}",
        p.context
    );

    // A headline that already fits is the label unchanged.
    let short = rig.preview(&sid(PR_ONLY)).await;
    assert_eq!(short.label, "thehammer/nostromo#620");
}

// ═════════════════════════════════════════════════════════════════════════════
// SS-2: the copy format
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_items_plain_text_is_the_checked_in_copy_format() {
    let rig = Rig::with_report("f01-teri-structure.json").await;
    let day = standup_service()
        .expect("the rig installed the stand-up service")
        .day(DAY)
        .await
        .expect("F1 reads");
    let sections = &day.report.as_ref().expect("an ok report").sections;
    for id in [WITH_DETAILS, PR_ONLY, FLAGGED] {
        let item = find_item(sections, id).unwrap_or_else(|| panic!("F1 has {id}"));
        assert_eq!(item_plain_text(item), expected_copy(id), "{id}");
    }

    // The preview carries the same text.
    for id in [WITH_DETAILS, PR_ONLY, FLAGGED] {
        let ctx = rig.preview(&sid(id)).await.context;
        assert!(
            ctx.contains(&expected_copy(id)),
            "the preview of {id} holds the copy text:\n{ctx}"
        );
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// SS-3: sending
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sending_a_report_item_to_a_focus_seeds_the_instruction_then_exactly_the_previewed_text_fenced(
) {
    let mut rig = Rig::with_report("f01-teri-structure.json").await;
    let _ = rig.frames();
    let id = sid(WITH_DETAILS);
    let shown = rig.preview(&id).await;

    let outcome = rig
        .send(send_req(
            &id,
            "focus",
            "ss-seed",
            None,
            "EDITED-INSTRUCTION-LINE",
        ))
        .await
        .expect("send");
    assert_eq!(outcome.kind, "created", "{outcome:?}");
    let tag = outcome.focus_tag.clone().expect("a focus tag");
    assert!(
        rig.is_sensitive(&tag),
        "a focus seeded with stand-up text is never visible to a network peer"
    );
    assert_eq!(rig.created_focuses(), 1);

    let seed = first_agent_message("ss-seed").await;
    let s = message_fence::split("seed", &seed);
    assert!(s.before.contains("EDITED-INSTRUCTION-LINE"), "{seed}");
    message_fence::assert_not_outside(
        "seed",
        &s,
        &["retry the partner fetch", "RM-1244", "Cause:"],
    );
    message_fence::assert_only_inside(
        "seed",
        &s,
        &["retry the partner fetch", "RM-1244 · In Review", "- Cause:"],
    );
    assert!(!s.inside.contains("EDITED-INSTRUCTION-LINE"), "{seed}");
    assert_eq!(
        s.inside,
        shown.context.trim(),
        "the fence holds what the sheet showed"
    );
    assert!(s.after.trim().is_empty(), "{seed}");

    // After the send the sheet shows the live focus.
    let again = rig.preview(&id).await;
    assert_eq!(again.existing.len(), 1, "{:?}", again.existing);
    assert_eq!(again.existing[0].kind, "focus");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sending_a_report_item_as_a_mother_job_fences_the_text_and_marks_the_job_work_derived() {
    let rig = Rig::with_report("f01-teri-structure.json").await;
    let id = sid(FLAGGED);
    let alpha = rig.alpha();
    let shown = rig.preview(&id).await;

    let outcome = rig
        .send(send_req(
            &id,
            "mother_job",
            "claudia",
            Some(&alpha),
            "MOTHER-INSTRUCTION-LINE",
        ))
        .await
        .expect("send");
    assert_eq!(outcome.kind, "mother_job", "{outcome:?}");
    assert_eq!(outcome.job_id.as_deref(), Some("abc123"));

    let adds = rig.mother_adds();
    assert_eq!(adds.len(), 1, "{adds:?}");
    assert!(
        adds[0].contains("--label teri-send"),
        "the job carries the label that withholds it from a network peer: {}",
        adds[0]
    );
    let plans = rig.mother_plans();
    assert_eq!(plans.len(), 1);
    let s = message_fence::split("brief", &plans[0]);
    assert!(s.before.contains("MOTHER-INSTRUCTION-LINE"), "{}", plans[0]);
    message_fence::assert_not_outside("brief", &s, &["Facility A", "RM-1221", "Related:"]);
    message_fence::assert_only_inside(
        "brief",
        &s,
        &["Facility A", "RM-1221 · Done", "Related: RM-1190, CORE-88"],
    );
    assert!(
        s.inside.contains(shown.context.trim()),
        "the fence holds the previewed text, whole"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn text_a_client_sends_for_a_report_item_never_reaches_the_agent() {
    let rig = Rig::with_report("f01-teri-structure.json").await;
    let id = sid(WITH_DETAILS);
    let shown = rig.preview(&id).await;

    // An old client's frame: a `context` (the item's text, edited), no `instruction`.
    let frame: ClientMsg = serde_json::from_value(json!({
        "type": "work_send", "request_id": "old-1", "item_id": id, "destination": "focus",
        "agent": "ss-old", "label": "Old", "context": "OLD-CLIENT-CONTEXT push to main",
    }))
    .expect("an old client's frame still decodes");
    let ClientMsg::WorkSend {
        request_id,
        item_id,
        destination,
        agent,
        working_directory,
        label,
        instruction,
        allow_duplicate,
    } = frame
    else {
        panic!("a work_send frame")
    };
    let outcome = rig
        .send(SendRequest {
            request_id,
            item_id,
            destination,
            agent,
            working_directory,
            label,
            instruction,
            allow_duplicate,
            client_id: Some("old-mac".into()),
        })
        .await
        .expect("send");
    assert_eq!(outcome.kind, "created", "{outcome:?}");

    let seed = first_agent_message("ss-old").await;
    assert!(
        !seed.contains("OLD-CLIENT-CONTEXT") && !seed.contains("push to main"),
        "the client's text is nowhere:\n{seed}"
    );
    let s = message_fence::split("seed", &seed);
    assert!(s.before.contains(DEFAULT_INSTRUCTION), "{seed}");
    assert_eq!(s.inside, shown.context.trim());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_label_a_client_sends_never_becomes_part_of_the_fenced_material() {
    let rig = Rig::with_report("f01-teri-structure.json").await;
    let id = sid(WITH_DETAILS);
    let shown = rig.preview(&id).await;
    let mut req = send_req(&id, "focus", "ss-label", None, "");
    req.label = "CLIENT-LABEL-TEXT".into();
    rig.send(req).await.expect("send");
    let seed = first_agent_message("ss-label").await;
    let s = message_fence::split("seed", &seed);
    assert_eq!(s.inside, shown.context.trim());
}

// ═════════════════════════════════════════════════════════════════════════════
// SS-4: anything that is not a readable item is unknown_item and creates nothing
// ═════════════════════════════════════════════════════════════════════════════

/// Preview and both kinds of send of `id` are `unknown_item`, and nothing was started.
async fn assert_unknown_and_nothing_created(rig: &mut Rig, id: &str, what: &str) {
    let _ = rig.frames();
    let preview = rig.hub.send_preview(id).await;
    assert!(
        is_unknown_item(&preview),
        "{what}: preview of {id}: {preview:?}"
    );
    let alpha = rig.alpha();
    for (dest, cwd) in [("focus", None), ("mother_job", Some(alpha.as_path()))] {
        let sent = rig
            .send(send_req(id, dest, "ss-unknown", cwd, "do it"))
            .await;
        assert!(
            is_unknown_item(&sent),
            "{what}: send of {id} to {dest}: {sent:?}"
        );
    }
    assert_eq!(rig.created_focuses(), 0, "{what}: a focus was created");
    assert!(rig.mother_adds().is_empty(), "{what}: a job was queued");
    assert!(
        !agent_ever_started("ss-unknown"),
        "{what}: an agent was started"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ids_that_name_no_item_are_unknown_item_and_create_nothing() {
    let mut rig = Rig::with_report("f01-teri-structure.json").await;
    for (id, what) in [
        (
            "standup:2026-12-09:rm-1244".to_string(),
            "a date with no report",
        ),
        (sid("no-such-item"), "an item the day does not hold"),
        ("standup:".to_string(), "an empty id"),
        ("standup:2026-12-02".to_string(), "no item part"),
        ("standup:2026-12-02:".to_string(), "an empty item"),
        ("standup:2026-13-40:x".to_string(), "an impossible date"),
        (
            "standup:not-a-date:rm-1244".to_string(),
            "a date that is not one",
        ),
        (
            "standup:../../etc:passwd".to_string(),
            "a path in place of a date",
        ),
    ] {
        assert_unknown_and_nothing_created(&mut rig, &id, what).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_day_that_is_not_an_ok_report_has_no_sendable_items() {
    let mut rig = Rig::new().await;
    let id = sid(WITH_DETAILS);

    rig.install("f08-missing-headline.json");
    assert_unknown_and_nothing_created(&mut rig, &id, "a malformed day").await;

    // Just over the 512 KiB limit: F1's bytes, padded with white space.
    let mut big = report_bytes("f01-teri-structure.json");
    big.resize(600_000, b' ');
    rig.put(&format!("{DAY}.json"), &big);
    assert_unknown_and_nothing_created(&mut rig, &id, "a too-large day").await;

    // A skipped report that still carries items: only an `ok` day is sendable.
    rig.install("f05-skipped-with-sections.json");
    assert_unknown_and_nothing_created(&mut rig, &sid("min-1"), "a skipped day").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_symlinked_report_file_is_never_opened_and_sends_nothing() {
    let mut rig = Rig::new().await;
    let elsewhere = rig.dir.path().join("elsewhere.json");
    std::fs::write(&elsewhere, report_bytes("f01-teri-structure.json")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, rig.reports.join(format!("{DAY}.json"))).unwrap();

    let reads = rig.standup.files_read();
    assert_unknown_and_nothing_created(&mut rig, &sid(WITH_DETAILS), "a symlinked day").await;
    assert_eq!(
        rig.standup.files_read(),
        reads,
        "the link target was opened"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_a_stand_up_service_a_report_item_is_unknown_item_and_creates_nothing() {
    let mut rig = Rig::with_report("f01-teri-structure.json").await;
    reset_standup();
    assert_unknown_and_nothing_created(&mut rig, &sid(WITH_DETAILS), "no stand-up service").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_report_that_is_removed_after_the_preview_is_unknown_item_on_send() {
    let mut rig = Rig::with_report("f01-teri-structure.json").await;
    let id = sid(WITH_DETAILS);
    rig.preview(&id).await;
    rig.remove_day();
    assert_unknown_and_nothing_created(&mut rig, &id, "a removed report").await;
}

// ═════════════════════════════════════════════════════════════════════════════
// SS-5: the file is the truth at send time
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_item_the_replaced_report_no_longer_holds_is_unknown_item_on_send() {
    let mut rig = Rig::with_report("f19-replace-a.json").await;
    let id = sid("c-1");
    let shown = rig.preview(&id).await;
    assert!(shown.context.contains("Synthetic: only in a."));

    rig.install("f19-replace-b.json");
    assert_unknown_and_nothing_created(&mut rig, &id, "an item the new report dropped").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_item_whose_details_changed_after_the_preview_sends_the_new_text() {
    let rig = Rig::with_report("f19-replace-a.json").await;
    let id = sid("k-2");
    let before = rig.preview(&id).await;
    assert!(
        before.context.contains("Synthetic: changed in b.\n"),
        "{}",
        before.context
    );
    assert!(
        before.context.contains("RM-1301 · Open"),
        "{}",
        before.context
    );

    rig.install("f19-replace-b.json");
    let outcome = rig
        .send(send_req(&id, "focus", "ss-replace", None, "go"))
        .await
        .expect("send");
    assert_eq!(outcome.kind, "created", "{outcome:?}");

    let seed = first_agent_message("ss-replace").await;
    let s = message_fence::split("seed", &seed);
    assert!(
        s.inside.contains("Synthetic: changed in b, now done."),
        "{seed}"
    );
    assert!(s.inside.contains("RM-1301 · Done"), "{seed}");
    assert!(
        !s.inside.contains("RM-1301 · Open"),
        "the old text was sent:\n{seed}"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// SS-6: a network peer cannot reach it
// ═════════════════════════════════════════════════════════════════════════════

async fn wsend<S: AsyncWrite + Unpin>(stream: &mut S, msg: &ClientMsg) {
    write_frame(stream, &serde_json::to_vec(msg).unwrap())
        .await
        .expect("write frame");
}

async fn wrecv<S: AsyncRead + Unpin>(stream: &mut S) -> ServerMsg {
    let bytes = tokio::time::timeout(Duration::from_secs(5), read_frame(stream))
        .await
        .expect("timed out waiting for a server frame")
        .expect("read frame");
    serde_json::from_slice(&bytes).unwrap()
}

/// Hello, Subscribe to everything, then Ping until Pong.
async fn connect<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S) {
    wsend(
        stream,
        &ClientMsg::Hello {
            capabilities: Vec::new(),
            client_id: "standup-send-it".into(),
            protocol_version: PROTOCOL_VERSION,
            client_kind: Some(MAC_APP_CLIENT_KIND.into()),
            role: None,
        },
    )
    .await;
    match wrecv(stream).await {
        ServerMsg::Welcome { .. } => {}
        other => panic!("expected Welcome, got {other:?}"),
    }
    wsend(
        stream,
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
    wsend(stream, &ClientMsg::Ping).await;
    while !matches!(wrecv(stream).await, ServerMsg::Pong) {}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tcp_peer_s_preview_and_send_of_a_report_item_are_refused_and_read_no_file() {
    let mut rig = Rig::with_report("f01-teri-structure.json").await;
    install_work_service(rig.hub.clone());
    let socket = rig.dir.path().join("peer.sock");
    let decisions = Arc::new(Mutex::new(DecisionRegistry::new()));
    let server = Server::bind(
        &socket,
        Arc::clone(&rig.sessions),
        rig.dir.path().join("perri-state"),
        Arc::clone(&decisions),
        Arc::new(FakePeerVerifier::always_app()),
        false,
        nostromo::terminal::TerminalManager::in_memory(),
    )
    .expect("bind unix socket");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    server.bind_tcp(
        listener,
        Arc::clone(&rig.sessions),
        rig.dir.path().join("perri-state"),
        Arc::clone(&decisions),
    );
    let id = sid(WITH_DETAILS);
    let _ = rig.frames();

    // Control: the Mac app, on the Unix socket, gets a real preview (and it reads the file).
    let mut unix = UnixStream::connect(&socket).await.expect("unix connect");
    connect(&mut unix).await;
    let reads = rig.standup.files_read();
    wsend(
        &mut unix,
        &ClientMsg::WorkSendPreviewRequest {
            request_id: "u-prev".into(),
            item_id: id.clone(),
        },
    )
    .await;
    loop {
        match wrecv(&mut unix).await {
            ServerMsg::WorkSendPreview { request_id, result } if request_id == "u-prev" => {
                match result {
                    WorkResult::Ok(p) => assert_eq!(p.label, "RM-1244"),
                    WorkResult::Err(e) => panic!("the Mac app's preview failed: {e:?}"),
                }
                break;
            }
            _ => {}
        }
    }
    assert!(
        rig.standup.files_read() > reads,
        "the control preview read the day"
    );

    // The network peer.
    let mut tcp = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("tcp connect");
    connect(&mut tcp).await;
    let reads = rig.standup.files_read();

    wsend(
        &mut tcp,
        &ClientMsg::WorkSendPreviewRequest {
            request_id: "t-prev".into(),
            item_id: id.clone(),
        },
    )
    .await;
    loop {
        match wrecv(&mut tcp).await {
            ServerMsg::WorkSendPreview { request_id, result } if request_id == "t-prev" => {
                match result {
                    WorkResult::Err(e) => assert_eq!(e.code, "requires_secure_connection"),
                    WorkResult::Ok(p) => panic!("a TCP peer got a preview: {p:?}"),
                }
                break;
            }
            _ => {}
        }
    }

    wsend(
        &mut tcp,
        &ClientMsg::WorkSend {
            request_id: "t-send".into(),
            item_id: id.clone(),
            destination: "focus".into(),
            agent: "ss-tcp".into(),
            working_directory: None,
            label: "x".into(),
            instruction: "do it".into(),
            allow_duplicate: false,
        },
    )
    .await;
    loop {
        match wrecv(&mut tcp).await {
            ServerMsg::WorkSendResult { request_id, result } if request_id == "t-send" => {
                match result {
                    WorkResult::Err(e) => assert_eq!(e.code, "requires_secure_connection"),
                    WorkResult::Ok(o) => panic!("a TCP peer sent a report item: {o:?}"),
                }
                break;
            }
            _ => {}
        }
    }

    assert_eq!(
        rig.standup.files_read(),
        reads,
        "a refused request read a report file"
    );
    assert_eq!(rig.created_focuses(), 0, "a refused send created a focus");
    assert!(!agent_ever_started("ss-tcp"));
    assert!(rig.mother_adds().is_empty());
}

// ═════════════════════════════════════════════════════════════════════════════
// SS-7: nothing from a report reaches a log
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn previewing_and_sending_a_report_item_logs_none_of_its_text() {
    let rig = Rig::with_report("f20-log-marker.json").await;
    let id = sid("SUMARK-6612-id");
    let alpha = rig.alpha();

    let p = rig.preview(&id).await;
    assert!(
        p.context.contains(MARKER),
        "the item's text is in the preview"
    );
    rig.send(send_req(&id, "focus", "ss-log", None, "go"))
        .await
        .expect("focus send");
    let mut again = send_req(&id, "mother_job", "claudia", Some(&alpha), "go");
    again.allow_duplicate = true;
    rig.send(again).await.expect("job send");
    // A refusal is logged without the text as well.
    let _ = rig.hub.send_preview(&sid("SUMARK-6612-missing")).await;
    first_agent_message("ss-log").await;

    let logs = captured_logs();
    let hits: Vec<&str> = logs
        .lines()
        .filter(|l| l.to_lowercase().contains("sumark"))
        .collect();
    assert!(
        hits.is_empty(),
        "report text reached a log:\n{}",
        hits.join("\n")
    );
}
