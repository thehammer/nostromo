//! The stand-up source over a real folder: which files count, how they are
//! read, and what is published when the folder changes
//! (`docs/standup-reports.md`, "Folder and names", "Day facts", "Wire").
//!
//! Every test runs a real `StandupHandle` against a temp folder under a temp
//! `$HOME` (never the real `~/.claude`). Dates come from an injected clock
//! pinned at `2026-12-02T15:50:00Z` (9:50 am CT) unless a test says otherwise;
//! the real clock is used only for the OS file-event latency, with generous
//! ceilings. Time-driven behaviour (the meeting starting, midnight, the
//! debounce bound) runs under tokio's paused clock.
//!
//! Nothing here asserts what is logged except the SD-18 log tests at the end:
//! no part of a report may reach a log.

use std::collections::BTreeSet;
use std::ffi::CString;
use std::io::Write as _;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use nostromo::data::authored_prs::{Clock, TokioClock};
use nostromo::data::standup::contract::{item_count, parse, ParseCtx, MAX_FILE_BYTES};
use nostromo::data::standup::day_facts::{
    derive_today, DayFacts, DerivedDay, StandupDayFacts, UnknownDayFacts,
};
use nostromo::data::standup::folder::Reader;
use nostromo::data::standup::wire::{
    FolderState, MalformedCode, StandupOutcome, StandupState, TodayKind,
};
use nostromo::data::standup::{spawn, StandupDeps, StandupHandle};
use nostromo::data::work::credentials::JiraSite;
use nostromo::data::work::WorkResult;
use nostromo::ipc::protocol::{ServerMsg, MAX_FRAME_LEN};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::{broadcast, watch};

const JIRA: &str = "example.atlassian.net";

// ── environment ───────────────────────────────────────────────────────────────

/// `$HOME` points at a temp dir for the whole process: nothing here may touch
/// the real `~/.claude` or `~/.mother`.
fn isolate_home() {
    static HOME: OnceLock<TempDir> = OnceLock::new();
    HOME.get_or_init(|| {
        let dir = TempDir::new().expect("tempdir for $HOME");
        std::env::set_var("HOME", dir.path());
        dir
    });
}

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/standup")
}

fn fixture_bytes(file: &str) -> Vec<u8> {
    std::fs::read(fixtures().join("reports").join(file)).unwrap_or_else(|e| panic!("{file}: {e}"))
}

fn fixture_json(file: &str) -> Value {
    serde_json::from_slice(&fixture_bytes(file)).unwrap()
}

fn manifest() -> Vec<Value> {
    let text = std::fs::read_to_string(fixtures().join("expected.json")).unwrap();
    serde_json::from_str::<Value>(&text).unwrap()["files"]
        .as_array()
        .unwrap()
        .clone()
}

fn utc(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

fn date(s: &str) -> NaiveDate {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
}

/// 9:50 am CT on the day of the 12-02 stand-up.
fn pinned_start() -> DateTime<Utc> {
    utc("2026-12-02T15:50:00Z")
}

/// A wall clock that never moves.
struct Pinned(DateTime<Utc>);

impl Clock for Pinned {
    fn now(&self) -> DateTime<Utc> {
        self.0
    }
}

/// What the calendar says, fixed.
struct FakeFacts(DayFacts);

impl StandupDayFacts for FakeFacts {
    fn for_date(&self, _date: NaiveDate) -> DayFacts {
        self.0.clone()
    }

    fn changed(&self) -> Option<watch::Receiver<()>> {
        None
    }
}

fn jira_site(scratch: &Path) -> JiraSite {
    JiraSite::new(Some(JIRA.to_string()), scratch.join("no-credentials.env"))
}

// ── a running source over a temp folder ───────────────────────────────────────

struct Env {
    /// Holds the temp tree (`<tmp>/.claude/standup-reports`, `<tmp>/elsewhere`).
    tmp: TempDir,
    dir: PathBuf,
    handle: StandupHandle,
    rx: broadcast::Receiver<ServerMsg>,
    _tx: broadcast::Sender<ServerMsg>,
}

impl Env {
    /// The source over `<tmp>/.claude/standup-reports`, which is created first
    /// unless `create_folder` is false.
    fn start(
        create_folder: bool,
        clock: Arc<dyn Clock>,
        facts: Arc<dyn StandupDayFacts>,
        debounce: Option<Duration>,
        seed: impl FnOnce(&Path),
    ) -> Env {
        isolate_home();
        install_log_capture();
        let tmp = TempDir::new().unwrap();
        let claude = tmp.path().join(".claude");
        std::fs::create_dir_all(&claude).unwrap();
        std::fs::create_dir_all(tmp.path().join("elsewhere")).unwrap();
        let dir = claude.join("standup-reports");
        if create_folder {
            std::fs::create_dir_all(&dir).unwrap();
        }
        seed(&dir);
        let (tx, rx) = broadcast::channel(256);
        let handle = spawn(StandupDeps {
            dir: dir.clone(),
            broadcast_tx: tx.clone(),
            republish_rx: None,
            jira_site: jira_site(tmp.path()),
            facts,
            clock,
            debounce,
        });
        Env {
            tmp,
            dir,
            handle,
            rx,
            _tx: tx,
        }
    }

    /// A pinned-clock source with a short debounce and no calendar knowledge.
    fn pinned(seed: impl FnOnce(&Path)) -> Env {
        Env::start(
            true,
            Arc::new(Pinned(pinned_start())),
            Arc::new(UnknownDayFacts),
            Some(Duration::from_millis(40)),
            seed,
        )
    }

    fn elsewhere(&self) -> PathBuf {
        self.tmp.path().join("elsewhere")
    }

    /// The next `StandupState` frame (any), within a real-time ceiling.
    async fn next_state(&mut self) -> StandupState {
        self.next_state_where("any state", |_| true).await
    }

    /// The first `StandupState` frame `pred` accepts, within a real-time ceiling.
    async fn next_state_where(
        &mut self,
        what: &str,
        pred: impl Fn(&StandupState) -> bool,
    ) -> StandupState {
        let rx = &mut self.rx;
        let wait = async {
            loop {
                match rx.recv().await {
                    Ok(ServerMsg::StandupState { state }) if pred(&state) => return state,
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => panic!("channel closed"),
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(10), wait)
            .await
            .unwrap_or_else(|_| panic!("no state frame for {what} within 10 s"))
    }

    /// Every `StandupState` already waiting.
    fn drain_states(&mut self) -> Vec<StandupState> {
        let mut out = Vec::new();
        loop {
            match self.rx.try_recv() {
                Ok(ServerMsg::StandupState { state }) => out.push(state),
                Ok(_) | Err(broadcast::error::TryRecvError::Lagged(_)) => {}
                Err(_) => return out,
            }
        }
    }

    /// Nothing is published for `settle` after this call.
    async fn assert_nothing_published(&mut self, settle: Duration, why: &str) {
        self.drain_states();
        tokio::time::sleep(settle).await;
        let later = self.drain_states();
        assert!(
            later.is_empty(),
            "{why}: published {} state(s): {later:?}",
            later.len()
        );
    }
}

/// Write `bytes` as `dir/name` the way the generator does: a dot-named temp
/// file in the same folder, then a rename.
fn put(dir: &Path, name: &str, bytes: &[u8]) {
    let tmp = dir.join(format!(".{name}.tmp"));
    std::fs::write(&tmp, bytes).unwrap();
    std::fs::rename(&tmp, dir.join(name)).unwrap();
}

fn put_fixture(dir: &Path, file: &str, as_name: &str) {
    put(dir, as_name, &fixture_bytes(file));
}

/// A valid `ok` report for `d` (an hour before the meeting).
fn ok_report(d: &str) -> Vec<u8> {
    let day = date(d);
    let mut v = fixture_json("f19-replace-a.json");
    v["report_date"] = json!(d);
    v["generated_at"] = json!(format!("{d}T09:45:00-06:00"));
    v["window"] = json!({
        "start": format!("{}T10:00:00-06:00", day.pred_opt().unwrap()),
        "end": format!("{d}T10:00:00-06:00"),
    });
    serde_json::to_vec(&v).unwrap()
}

fn skipped_report(d: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "schema_version": 1, "report_date": d, "status": "skipped",
        "generated_at": format!("{d}T15:45:00Z"), "reason": "manual",
    }))
    .unwrap()
}

fn mkfifo(path: &Path) {
    let c = CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: `c` is a valid NUL-terminated path.
    let rc = unsafe { libc::mkfifo(c.as_ptr(), 0o600) };
    assert_eq!(
        rc,
        0,
        "mkfifo {path:?}: {}",
        std::io::Error::last_os_error()
    );
}

/// Let the source task run what is due (time is paused; nothing else moves it).
/// A state build runs on a blocking thread, which yielding cannot wait for, so
/// this also spends a little real time on a blocking task of its own (tokio
/// does not auto-advance paused time while one runs).
async fn let_source_run() {
    for _ in 0..3 {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(100)))
            .await
            .unwrap();
    }
}

fn day_dates(state: &StandupState) -> Vec<String> {
    state.days.iter().map(|d| d.date.clone()).collect()
}

fn latest_headline(state: &StandupState, id: &str) -> Option<String> {
    fn find(sections: &[nostromo::data::standup::wire::Section], id: &str) -> Option<String> {
        for s in sections {
            if let Some(i) = s.items.iter().find(|i| i.id == id) {
                return Some(i.headline.clone());
            }
            if let Some(h) = find(&s.sections, id) {
                return Some(h);
            }
        }
        None
    }
    find(&state.latest.as_ref()?.report.as_ref()?.sections, id)
}

// ── SD-12: what counts as a report ────────────────────────────────────────────

/// Everything the folder must not treat as a report, created in `dir`.
fn create_non_reports(dir: &Path, elsewhere: &Path) {
    // A symlinked `.json` (its target is a perfectly valid report for today).
    let target = elsewhere.join("outside.json");
    std::fs::write(&target, fixture_bytes("f01-teri-structure.json")).unwrap();
    std::os::unix::fs::symlink(&target, dir.join("2026-12-02.json")).unwrap();
    // The generator's temp and claim files, a foreign name, and a folder
    // that is named like a report.
    std::fs::write(dir.join(".2026-12-02.json.tmp"), b"{ not even json").unwrap();
    std::fs::write(dir.join(".2026-12-02.claim"), b"claimed").unwrap();
    std::fs::write(dir.join("notes.json"), b"{}").unwrap();
    std::fs::create_dir(dir.join("2026-12-05.json")).unwrap();
}

fn assert_only_yesterday(state: &StandupState) {
    assert_eq!(state.folder, FolderState::Ready);
    assert_eq!(
        day_dates(state),
        vec!["2026-12-01".to_string()],
        "{state:?}"
    );
    assert!(state.days.iter().all(|d| d.outcome == StandupOutcome::Ok));
    assert_eq!(state.today_state.kind, TodayKind::None);
}

#[tokio::test]
async fn names_that_are_not_reports_are_absent_not_malformed_when_the_source_starts() {
    let mut env = Env::pinned(|dir| {
        put(dir, "2026-12-01.json", &ok_report("2026-12-01"));
        let elsewhere = dir.parent().unwrap().parent().unwrap().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        create_non_reports(dir, &elsewhere);
    });
    let first = env.next_state().await;
    assert_only_yesterday(&first);
    assert_eq!(first.last_good.as_deref(), Some("2026-12-01"));
}

#[tokio::test]
async fn creating_names_that_are_not_reports_publishes_nothing_and_changes_nothing() {
    let mut env = Env::pinned(|dir| put(dir, "2026-12-01.json", &ok_report("2026-12-01")));
    let first = env.next_state().await;
    assert_only_yesterday(&first);
    env.assert_nothing_published(Duration::from_millis(300), "settled")
        .await;
    let before = env.handle.state();

    create_non_reports(&env.dir, &env.elsewhere());
    env.handle.refresh();
    env.assert_nothing_published(Duration::from_millis(1500), "non-report names")
        .await;
    assert_eq!(env.handle.state(), before);
    assert_only_yesterday(&env.handle.state());
}

#[tokio::test]
async fn a_symlinked_report_is_never_read_for_a_state_or_a_day_request() {
    let env = Env::pinned(|_| {});
    let elsewhere = env.elsewhere();
    let target = elsewhere.join("outside.json");
    std::fs::write(&target, fixture_bytes("f01-teri-structure.json")).unwrap();
    std::os::unix::fs::symlink(&target, env.dir.join("2026-12-02.json")).unwrap();
    env.handle.refresh();
    tokio::time::sleep(Duration::from_millis(400)).await;

    let reads = env.handle.files_read();
    let err = env
        .handle
        .day("2026-12-02")
        .await
        .expect_err("a link is not a report");
    assert_eq!(err.code, "unknown_item");
    assert_eq!(env.handle.files_read(), reads, "the link target was opened");
    assert!(env.handle.state().days.is_empty());
    assert_eq!(env.handle.state().today_state.kind, TodayKind::None);
}

#[tokio::test]
async fn a_day_request_for_a_symlink_answers_unknown_item_without_opening_the_target() {
    // The target is a FIFO already holding a perfectly valid report. A reader
    // that followed the link would either block or, as here, get the bytes and
    // render them; either way the test fails.
    let env = Env::pinned(|_| {});
    let fifo = env.elsewhere().join("pipe.json");
    mkfifo(&fifo);
    let mut writer = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&fifo)
        .expect("hold the FIFO open");
    writer
        .write_all(&fixture_bytes("f01-teri-structure.json"))
        .unwrap();
    std::os::unix::fs::symlink(&fifo, env.dir.join("2026-12-03.json")).unwrap();

    let reads = env.handle.files_read();
    let answer = tokio::time::timeout(Duration::from_secs(5), env.handle.day("2026-12-03"))
        .await
        .expect("answered, did not block on the FIFO");
    let err = answer.expect_err("a link is not a report");
    assert_eq!(err.code, "unknown_item");
    assert_eq!(env.handle.files_read(), reads, "the link target was opened");
    drop(writer);
}

#[tokio::test]
async fn a_fifo_named_like_a_report_is_not_listed_and_not_opened() {
    let env = Env::pinned(|_| {});
    mkfifo(&env.dir.join("2026-12-02.json"));
    env.handle.refresh();
    tokio::time::sleep(Duration::from_millis(400)).await;
    let reads = env.handle.files_read();
    let answer = tokio::time::timeout(Duration::from_secs(5), env.handle.day("2026-12-02"))
        .await
        .expect("answered, did not block on the FIFO");
    assert!(answer.is_err());
    assert_eq!(env.handle.files_read(), reads);
    assert!(env.handle.state().days.is_empty());
}

#[tokio::test]
async fn a_day_with_only_a_markdown_file_is_markdown_only_with_its_absolute_path() {
    let mut env = Env::pinned(|dir| {
        std::fs::write(dir.join("2026-12-01.md"), b"# notes for humans").unwrap();
        put(dir, "2026-11-30.json", &ok_report("2026-11-30"));
    });
    let state = env.next_state().await;
    let md_day = state
        .days
        .iter()
        .find(|d| d.date == "2026-12-01")
        .expect("listed");
    assert_eq!(md_day.outcome, StandupOutcome::MarkdownOnly);
    assert!(md_day.has_md && !md_day.has_json);

    let day = env.handle.day("2026-12-01").await.expect("the md-only day");
    assert_eq!(day.outcome, StandupOutcome::MarkdownOnly);
    assert!(day.has_md && day.report.is_none());
    let path = PathBuf::from(day.md_path.expect("md_path"));
    assert!(path.is_absolute(), "{path:?}");
    assert_eq!(path.file_name().unwrap(), "2026-12-01.md");
    assert_eq!(
        path.canonicalize().unwrap(),
        env.dir.join("2026-12-01.md").canonicalize().unwrap()
    );
    // An md-only day is never "the latest report" and never last_good.
    assert_eq!(state.last_good.as_deref(), Some("2026-11-30"));
    assert_eq!(state.latest.as_ref().unwrap().date, "2026-11-30");
}

#[tokio::test]
async fn a_json_with_a_markdown_companion_notes_it_and_still_renders() {
    let mut env = Env::pinned(|dir| {
        put(dir, "2026-12-02.json", &ok_report("2026-12-02"));
        std::fs::write(dir.join("2026-12-02.md"), b"# human copy").unwrap();
    });
    let state = env.next_state().await;
    let today = state.latest.expect("today's report");
    assert_eq!(today.outcome, StandupOutcome::Ok);
    assert!(today.has_md);
    let path = PathBuf::from(today.md_path.expect("md_path"));
    assert!(path.is_absolute());
    assert_eq!(path.file_name().unwrap(), "2026-12-02.md");
    let entry = &state.days[0];
    assert!(entry.has_json && entry.has_md);
}

#[tokio::test]
async fn a_symlinked_folder_is_not_set_up_and_nothing_behind_it_is_read() {
    // The real folder, with a valid report for today, lives elsewhere; the
    // reports folder is a link to it.
    let mut env = Env::start(
        false,
        Arc::new(Pinned(pinned_start())),
        Arc::new(UnknownDayFacts),
        Some(Duration::from_millis(40)),
        |dir| {
            let real = dir
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("elsewhere/real-reports");
            std::fs::create_dir_all(&real).unwrap();
            put(&real, "2026-12-02.json", &ok_report("2026-12-02"));
            std::os::unix::fs::symlink(&real, dir).unwrap();
        },
    );
    let state = env.next_state().await;
    assert_eq!(state.folder, FolderState::NotSetUp);
    assert!(state.days.is_empty() && state.latest.is_none() && state.last_good.is_none());
    assert_eq!(state.today_state.kind, TodayKind::None);
    env.handle.refresh();
    env.assert_nothing_published(Duration::from_millis(400), "a rescan of a linked folder")
        .await;
    let reads = env.handle.files_read();
    let err = env
        .handle
        .day("2026-12-02")
        .await
        .expect_err("nothing behind a link");
    assert_eq!(err.code, "unknown_item");
    assert_eq!(env.handle.files_read(), reads);
    assert_eq!(reads, 0, "nothing behind the link was opened");
}

// ── SD-13: live updates ───────────────────────────────────────────────────────

#[tokio::test]
async fn writing_todays_file_by_temp_and_rename_publishes_it_without_a_restart() {
    let mut env = Env::pinned(|_| {});
    let first = env.next_state().await;
    assert_eq!(first.folder, FolderState::Ready);
    assert_eq!(first.today_state.kind, TodayKind::None);

    let started = Instant::now();
    put_fixture(&env.dir, "f01-teri-structure.json", "2026-12-02.json");
    let state = env
        .next_state_where("today's report", |s| s.today_state.kind == TodayKind::Ok)
        .await;
    eprintln!("today's report was published after {:?}", started.elapsed());
    assert_eq!(state.today, "2026-12-02");
    assert_eq!(state.today_state.count, Some(14));
    let latest = state.latest.as_ref().expect("latest");
    assert_eq!(latest.date, "2026-12-02");
    assert_eq!(latest.outcome, StandupOutcome::Ok);
    assert_eq!(state.last_good.as_deref(), Some("2026-12-02"));
    assert_eq!(item_count(latest), Some(14));
    assert_eq!(env.handle.state(), state, "state() is what was published");
    assert_eq!(state.jira_host.as_deref(), Some(JIRA));
}

#[tokio::test]
async fn replacing_a_report_publishes_the_new_digest_and_content() {
    let mut env = Env::pinned(|dir| put_fixture(dir, "f19-replace-a.json", "2026-12-02.json"));
    let a = env.next_state().await;
    let a_day = a.latest.clone().expect("a");
    assert_eq!(item_count(&a_day), Some(3));
    assert_eq!(
        latest_headline(&a, "k-2").as_deref(),
        Some("Synthetic: changed in b.")
    );

    put_fixture(&env.dir, "f19-replace-b.json", "2026-12-02.json");
    let b = env
        .next_state_where("the replacement", |s| {
            s.latest.as_ref().is_some_and(|d| d.digest != a_day.digest)
        })
        .await;
    let b_day = b.latest.as_ref().unwrap();
    assert_ne!(b_day.digest, a_day.digest);
    assert_eq!(b.today_state.count, Some(4));
    assert_eq!(
        latest_headline(&b, "k-2").as_deref(),
        Some("Synthetic: changed in b, now done.")
    );
    assert!(latest_headline(&b, "c-1").is_none(), "a's item is gone");
    assert!(latest_headline(&b, "c-3").is_some());
    assert_eq!(
        b_day.report.as_ref().unwrap().generated_line,
        "generated 9:50 am CT"
    );
    // The day request reads the same new file.
    let fresh = env.handle.day("2026-12-02").await.unwrap();
    assert_eq!(fresh.digest, b_day.digest);
}

#[tokio::test]
async fn rewriting_a_file_with_identical_bytes_publishes_nothing() {
    let mut env = Env::pinned(|dir| put_fixture(dir, "f19-replace-b.json", "2026-12-02.json"));
    let first = env.next_state().await;
    env.assert_nothing_published(Duration::from_millis(300), "settled")
        .await;

    put_fixture(&env.dir, "f19-replace-b.json", "2026-12-02.json");
    env.assert_nothing_published(Duration::from_millis(1500), "an identical rewrite")
        .await;
    assert_eq!(env.handle.state(), first);
}

#[tokio::test]
async fn deleting_todays_file_publishes_the_day_as_gone() {
    let mut env = Env::pinned(|dir| {
        put(dir, "2026-12-01.json", &ok_report("2026-12-01"));
        put_fixture(dir, "f19-replace-a.json", "2026-12-02.json");
    });
    let first = env.next_state().await;
    assert_eq!(first.today_state.kind, TodayKind::Ok);
    std::fs::remove_file(env.dir.join("2026-12-02.json")).unwrap();
    let after = env
        .next_state_where("the removal", |s| s.today_state.kind == TodayKind::None)
        .await;
    assert_eq!(after.latest.as_ref().unwrap().date, "2026-12-01");
    assert_eq!(after.last_good.as_deref(), Some("2026-12-01"));
    assert_eq!(day_dates(&after), vec!["2026-12-01".to_string()]);
}

/// Drive tokio's paused clock in small steps, letting OS file events arrive in
/// between (the source reads files inline, so only its timers are virtual).
/// The first state matching `pred`, and the virtual time it took.
async fn advance_until(
    env: &mut Env,
    limit: Duration,
    pred: impl Fn(&StandupState) -> bool,
) -> Option<(StandupState, Duration)> {
    let step = Duration::from_millis(50);
    let mut elapsed = Duration::ZERO;
    while elapsed <= limit {
        std::thread::sleep(Duration::from_millis(15));
        tokio::time::advance(step).await;
        elapsed += step;
        for state in env.drain_states() {
            if pred(&state) {
                return Some((state, elapsed));
            }
        }
    }
    None
}

#[tokio::test(start_paused = true)]
async fn a_changed_file_is_published_within_two_seconds_of_the_debounce_clock() {
    // The default debounce (250 ms, never later than 2 s after the first
    // event of a burst), on a clock the test drives.
    let mut env = Env::start(
        true,
        Arc::new(TokioClock::new(pinned_start())),
        Arc::new(UnknownDayFacts),
        None,
        |_| {},
    );
    let first = env.next_state().await;
    assert_eq!(first.today_state.kind, TodayKind::None);

    put_fixture(&env.dir, "f19-replace-a.json", "2026-12-02.json");
    let (state, took) = advance_until(&mut env, Duration::from_secs(2), |s| {
        s.today_state.kind == TodayKind::Ok
    })
    .await
    .expect("not published within 2 s of the debounce clock");
    eprintln!("published after {took:?} of paused time");
    assert_eq!(state.today_state.count, Some(3));

    // A burst of rewrites inside the window is one publication, and still
    // arrives within the 2 s ceiling of the burst's first event.
    for i in 0..5 {
        let mut v = fixture_json("f19-replace-b.json");
        v["sections"][0]["sections"][0]["items"][0]["headline"] = json!(format!("burst {i}"));
        put(
            &env.dir,
            "2026-12-02.json",
            &serde_json::to_vec(&v).unwrap(),
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let (burst, took) = advance_until(&mut env, Duration::from_secs(2), |s| {
        latest_headline(s, "k-1").as_deref() == Some("burst 4")
    })
    .await
    .expect("the burst's last write was not published within 2 s");
    eprintln!("burst published after {took:?} of paused time");
    assert_eq!(burst.today_state.count, Some(4));
}

// ── SD-14: a folder that appears later ────────────────────────────────────────

#[tokio::test]
async fn a_missing_folder_is_not_set_up() {
    let mut env = Env::start(
        false,
        Arc::new(Pinned(pinned_start())),
        Arc::new(UnknownDayFacts),
        Some(Duration::from_millis(40)),
        |_| {},
    );
    let state = env.next_state().await;
    assert_eq!(state.folder, FolderState::NotSetUp);
    assert!(state.days.is_empty() && state.latest.is_none() && state.last_good.is_none());
    assert_eq!(state.today, "2026-12-02");
    assert_eq!(state.today_state.kind, TodayKind::None);
    assert_eq!(state.today_state.derived, Some(DerivedDay::Unknown));
    assert!(state.error_class.is_none());
}

#[tokio::test]
async fn creating_the_folder_with_a_report_publishes_ready_without_a_restart() {
    let mut env = Env::start(
        false,
        Arc::new(Pinned(pinned_start())),
        Arc::new(UnknownDayFacts),
        Some(Duration::from_millis(40)),
        |_| {},
    );
    assert_eq!(env.next_state().await.folder, FolderState::NotSetUp);

    std::fs::create_dir(&env.dir).unwrap();
    put_fixture(&env.dir, "f01-teri-structure.json", "2026-12-02.json");
    let ready = env
        .next_state_where("the folder appearing", |s| s.folder == FolderState::Ready)
        .await;
    // The report may land in this state or the next, depending on the race
    // between mkdir and the write; it must be there at the latest by the next.
    let ready = if ready.latest.is_some() {
        ready
    } else {
        env.next_state_where("the report", |s| s.latest.is_some())
            .await
    };
    assert_eq!(ready.today_state.kind, TodayKind::Ok);
    assert_eq!(ready.latest.unwrap().date, "2026-12-02");
}

#[tokio::test]
async fn once_the_folder_exists_later_files_are_still_noticed() {
    // The watcher must have moved from the parent to the folder itself: a file
    // written into the now-existing folder is seen without a restart.
    let mut env = Env::start(
        false,
        Arc::new(Pinned(pinned_start())),
        Arc::new(UnknownDayFacts),
        Some(Duration::from_millis(40)),
        |_| {},
    );
    assert_eq!(env.next_state().await.folder, FolderState::NotSetUp);
    std::fs::create_dir(&env.dir).unwrap();
    let ready = env
        .next_state_where("the empty folder", |s| s.folder == FolderState::Ready)
        .await;
    assert!(ready.days.is_empty());
    // Give the source time to move its watch before the next write.
    tokio::time::sleep(Duration::from_millis(500)).await;

    put_fixture(&env.dir, "f19-replace-a.json", "2026-12-02.json");
    let state = env
        .next_state_where("the report", |s| s.today_state.kind == TodayKind::Ok)
        .await;
    assert_eq!(state.today_state.count, Some(3));
}

#[tokio::test]
async fn removing_the_folder_goes_back_to_not_set_up() {
    let mut env = Env::pinned(|dir| put(dir, "2026-12-02.json", &ok_report("2026-12-02")));
    assert_eq!(env.next_state().await.today_state.kind, TodayKind::Ok);
    std::fs::remove_dir_all(&env.dir).unwrap();
    let state = env
        .next_state_where("the removal", |s| s.folder == FolderState::NotSetUp)
        .await;
    assert!(state.days.is_empty() && state.latest.is_none());
}

// ── SD-15: latest and last_good ───────────────────────────────────────────────

#[tokio::test]
async fn with_no_file_for_today_the_latest_is_yesterdays_ok_and_today_is_unknown() {
    let mut env = Env::pinned(|dir| put(dir, "2026-12-01.json", &ok_report("2026-12-01")));
    let state = env.next_state().await;
    assert_eq!(state.today, "2026-12-02");
    assert_eq!(state.today_state.kind, TodayKind::None);
    assert_eq!(state.today_state.derived, Some(DerivedDay::Unknown));
    assert_eq!(state.today_state.count, None);
    assert_eq!(state.today_state.meeting_start_line, None);
    let latest = state.latest.expect("latest");
    assert_eq!(latest.date, "2026-12-01");
    assert_eq!(latest.outcome, StandupOutcome::Ok);
    assert_eq!(state.last_good.as_deref(), Some("2026-12-01"));
}

#[tokio::test]
async fn a_skipped_day_today_is_the_latest_and_last_good_stays_the_newest_ok() {
    let mut env = Env::pinned(|dir| {
        put(dir, "2026-12-01.json", &ok_report("2026-12-01"));
        put_fixture(dir, "f05-skipped-manual.json", "2026-12-02.json");
    });
    let state = env.next_state().await;
    assert_eq!(state.today_state.kind, TodayKind::Skipped);
    assert_eq!(state.today_state.derived, None);
    let latest = state.latest.expect("latest");
    assert_eq!(latest.date, "2026-12-02");
    assert_eq!(latest.outcome, StandupOutcome::Skipped);
    assert_eq!(latest.report.unwrap().reason.as_deref(), Some("manual"));
    assert_eq!(state.last_good.as_deref(), Some("2026-12-01"));
}

#[tokio::test]
async fn a_failed_day_today_is_the_latest_and_last_good_stays_the_newest_ok() {
    let mut env = Env::pinned(|dir| {
        put(dir, "2026-11-30.json", &ok_report("2026-11-30"));
        put(dir, "2026-12-01.json", &ok_report("2026-12-01"));
        put_fixture(dir, "f06-failed-calendar.json", "2026-12-02.json");
    });
    let state = env.next_state().await;
    assert_eq!(state.today_state.kind, TodayKind::Failed);
    let latest = state.latest.expect("latest");
    assert_eq!(latest.date, "2026-12-02");
    assert_eq!(latest.outcome, StandupOutcome::Failed);
    assert_eq!(
        latest.report.unwrap().reason.as_deref(),
        Some("calendar_unavailable")
    );
    assert_eq!(state.last_good.as_deref(), Some("2026-12-01"));
    assert_eq!(
        day_dates(&env.handle.state()),
        vec!["2026-12-02", "2026-12-01", "2026-11-30"],
        "newest first"
    );
}

#[tokio::test]
async fn an_ok_day_today_is_both_the_latest_and_the_last_good() {
    let mut env = Env::pinned(|dir| {
        put(dir, "2026-12-01.json", &ok_report("2026-12-01"));
        put_fixture(dir, "f01-teri-structure.json", "2026-12-02.json");
    });
    let state = env.next_state().await;
    assert_eq!(state.today_state.kind, TodayKind::Ok);
    assert_eq!(state.today_state.count, Some(14));
    assert_eq!(state.latest.unwrap().date, "2026-12-02");
    assert_eq!(state.last_good.as_deref(), Some("2026-12-02"));
}

#[tokio::test]
async fn an_unreadable_file_today_is_reported_as_unreadable_and_is_never_last_good() {
    for (file, outcome, code) in [
        (
            "f08-duplicate-id.json",
            StandupOutcome::Malformed,
            Some(MalformedCode::DuplicateId),
        ),
        ("f10-201-items.json", StandupOutcome::TooLarge, None),
        ("f09-version-2.json", StandupOutcome::NewerVersion, None),
    ] {
        let mut env = Env::pinned(|dir| {
            put(dir, "2026-12-01.json", &ok_report("2026-12-01"));
            put_fixture(dir, file, "2026-12-02.json");
        });
        let state = env.next_state().await;
        assert_eq!(state.today_state.kind, TodayKind::Unreadable, "{file}");
        assert_eq!(state.last_good.as_deref(), Some("2026-12-01"), "{file}");
        let today = state.days.iter().find(|d| d.date == "2026-12-02").unwrap();
        assert_eq!(today.outcome, outcome, "{file}");
        let day = env.handle.day("2026-12-02").await.unwrap();
        assert_eq!(day.outcome, outcome, "{file}");
        assert_eq!(day.malformed_code, code, "{file}");
        assert!(day.report.is_none(), "{file}");
    }
}

#[tokio::test]
async fn at_most_365_days_are_listed_newest_first() {
    let mut env = Env::pinned(|dir| {
        let newest = date("2026-12-02");
        for back in 0..370 {
            let d = newest - chrono::Duration::days(back);
            put(dir, &format!("{d}.json"), &skipped_report(&d.to_string()));
        }
    });
    let state = env.next_state().await;
    assert_eq!(state.days.len(), 365);
    assert_eq!(state.days[0].date, "2026-12-02");
    let dates = day_dates(&state);
    let mut sorted = dates.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(dates, sorted);
    assert_eq!(dates.iter().collect::<BTreeSet<_>>().len(), 365);
}

// ── SD-6: which day is "today" ────────────────────────────────────────────────

#[tokio::test]
async fn today_is_the_central_date_whatever_the_process_zone_is() {
    // 04:30 UTC on 12-03 is 10:30 pm on 12-02 in Chicago (and 1:30 pm on 12-03 in Tokyo).
    let before = std::env::var_os("TZ");
    for zone in ["Asia/Tokyo", "UTC"] {
        std::env::set_var("TZ", zone);
        let mut env = Env::start(
            true,
            Arc::new(Pinned(utc("2026-12-03T04:30:00Z"))),
            Arc::new(UnknownDayFacts),
            Some(Duration::from_millis(40)),
            |dir| put(dir, "2026-12-02.json", &ok_report("2026-12-02")),
        );
        let state = env.next_state().await;
        assert_eq!(state.today, "2026-12-02", "TZ={zone}");
        assert_eq!(state.today_state.kind, TodayKind::Ok, "TZ={zone}");
        assert_eq!(state.latest.unwrap().date, "2026-12-02", "TZ={zone}");
    }
    match before {
        Some(v) => std::env::set_var("TZ", v),
        None => std::env::remove_var("TZ"),
    }
}

#[tokio::test(start_paused = true)]
async fn today_rolls_over_at_central_midnight_without_any_file_event() {
    // 11:50 pm CT on 12-02 (05:50 UTC on 12-03); Central midnight is 06:00 UTC.
    let mut env = Env::start(
        true,
        Arc::new(TokioClock::new(utc("2026-12-03T05:50:00Z"))),
        Arc::new(UnknownDayFacts),
        None,
        |dir| put(dir, "2026-12-02.json", &ok_report("2026-12-02")),
    );
    let first = env.next_state().await;
    assert_eq!(first.today, "2026-12-02");
    assert_eq!(first.today_state.kind, TodayKind::Ok);

    tokio::time::advance(Duration::from_secs(9 * 60)).await; // 11:59 pm
    env.drain_states();
    assert_eq!(env.handle.state().today, "2026-12-02");
    tokio::time::advance(Duration::from_secs(2 * 60)).await; // 12:01 am
    let_source_run().await;
    let after = env.drain_states();
    let rolled = after.last().expect("a state for the new day");
    assert_eq!(rolled.today, "2026-12-03");
    assert_eq!(rolled.today_state.kind, TodayKind::None);
    assert_eq!(rolled.latest.as_ref().unwrap().date, "2026-12-02");
}

// ── SD-16: day facts ──────────────────────────────────────────────────────────

fn instance(start: &str, cancelled: bool, declined: bool) -> DayFacts {
    DayFacts::Instance {
        start: utc(start),
        cancelled,
        declined,
    }
}

#[test]
fn every_derived_state_comes_from_the_facts_and_the_time() {
    let now = utc("2026-12-02T15:50:00Z");
    assert_eq!(derive_today(&DayFacts::Unknown, now), DerivedDay::Unknown);
    assert_eq!(
        derive_today(&DayFacts::NoInstance, now),
        DerivedDay::NoMeeting
    );
    assert_eq!(
        derive_today(&instance("2026-12-02T16:00:00Z", true, false), now),
        DerivedDay::Cancelled
    );
    assert_eq!(
        derive_today(&instance("2026-12-02T16:00:00Z", false, true), now),
        DerivedDay::Declined
    );
    assert_eq!(
        derive_today(&instance("2026-12-02T16:00:00Z", false, false), now),
        DerivedDay::Upcoming
    );
    assert_eq!(
        derive_today(&instance("2026-12-02T15:30:00Z", false, false), now),
        DerivedDay::Missed
    );
}

#[test]
fn cancelled_wins_over_declined() {
    let now = utc("2026-12-02T15:50:00Z");
    for start in ["2026-12-02T16:00:00Z", "2026-12-02T15:00:00Z"] {
        assert_eq!(
            derive_today(&instance(start, true, true), now),
            DerivedDay::Cancelled
        );
    }
}

#[test]
fn an_instance_starting_exactly_now_has_started_and_one_second_earlier_has_not() {
    let start = "2026-12-02T16:00:00Z";
    assert_eq!(
        derive_today(&instance(start, false, false), utc("2026-12-02T16:00:00Z")),
        DerivedDay::Missed
    );
    assert_eq!(
        derive_today(&instance(start, false, false), utc("2026-12-02T15:59:59Z")),
        DerivedDay::Upcoming
    );
}

#[tokio::test]
async fn production_facts_say_unknown_and_never_guess() {
    let mut env = Env::pinned(|_| {});
    let state = env.next_state().await;
    assert_eq!(state.today_state.kind, TodayKind::None);
    assert_eq!(state.today_state.derived, Some(DerivedDay::Unknown));
    assert_eq!(state.today_state.meeting_start_line, None);
    // And at every hour of the day, a source with no facts never claims a meeting.
    for at in [
        "2026-12-02T06:01:00Z",
        "2026-12-02T16:30:00Z",
        "2026-12-03T05:59:00Z",
    ] {
        let mut late = Env::start(
            true,
            Arc::new(Pinned(utc(at))),
            Arc::new(UnknownDayFacts),
            None,
            |_| {},
        );
        let state = late.next_state().await;
        assert_eq!(state.today_state.derived, Some(DerivedDay::Unknown), "{at}");
    }
}

#[tokio::test]
async fn a_source_publishes_each_derived_state_for_a_day_with_no_report() {
    for (facts, want, line) in [
        (DayFacts::NoInstance, DerivedDay::NoMeeting, None),
        (
            instance("2026-12-02T16:00:00Z", true, false),
            DerivedDay::Cancelled,
            None,
        ),
        (
            instance("2026-12-02T16:00:00Z", false, true),
            DerivedDay::Declined,
            None,
        ),
        (
            instance("2026-12-02T16:00:00Z", false, false),
            DerivedDay::Upcoming,
            Some("10:00 am CT"),
        ),
        (
            instance("2026-12-02T15:30:00Z", false, false),
            DerivedDay::Missed,
            Some("9:30 am CT"),
        ),
    ] {
        let mut env = Env::start(
            true,
            Arc::new(Pinned(pinned_start())),
            Arc::new(FakeFacts(facts)),
            None,
            |_| {},
        );
        let state = env.next_state().await;
        assert_eq!(state.today_state.kind, TodayKind::None, "{want:?}");
        assert_eq!(state.today_state.derived, Some(want));
        assert_eq!(
            state.today_state.meeting_start_line.as_deref(),
            line,
            "{want:?}"
        );
    }
}

#[tokio::test]
async fn a_report_file_for_today_overrides_what_the_calendar_says() {
    let mut env = Env::start(
        true,
        Arc::new(Pinned(pinned_start())),
        Arc::new(FakeFacts(instance("2026-12-02T15:30:00Z", false, false))),
        Some(Duration::from_millis(40)),
        |dir| put(dir, "2026-12-02.json", &ok_report("2026-12-02")),
    );
    let state = env.next_state().await;
    assert_eq!(state.today_state.kind, TodayKind::Ok);
    assert_eq!(state.today_state.derived, None);
    assert_eq!(state.today_state.meeting_start_line, None);
}

#[tokio::test(start_paused = true)]
async fn upcoming_becomes_missed_when_the_meeting_starts_with_no_file_system_event() {
    let mut env = Env::start(
        true,
        Arc::new(TokioClock::new(pinned_start())),
        Arc::new(FakeFacts(instance("2026-12-02T15:55:00Z", false, false))),
        None,
        |_| {},
    );
    let first = env.next_state().await;
    assert_eq!(first.today_state.derived, Some(DerivedDay::Upcoming));
    assert_eq!(
        first.today_state.meeting_start_line.as_deref(),
        Some("9:55 am CT")
    );

    tokio::time::advance(Duration::from_secs(4 * 60)).await; // 9:54 am
    let_source_run().await;
    assert!(
        env.drain_states()
            .iter()
            .all(|s| s.today_state.derived == Some(DerivedDay::Upcoming)),
        "flipped before the meeting started"
    );

    tokio::time::advance(Duration::from_secs(61)).await; // 9:55:01 am
    let_source_run().await;
    let flipped: Vec<_> = env
        .drain_states()
        .into_iter()
        .filter(|s| s.today_state.derived == Some(DerivedDay::Missed))
        .collect();
    assert_eq!(flipped.len(), 1, "exactly one publication when it flips");
    assert_eq!(flipped[0].today_state.kind, TodayKind::None);
    assert_eq!(
        flipped[0].today_state.meeting_start_line.as_deref(),
        Some("9:55 am CT")
    );
    assert_eq!(
        env.handle.state().today_state.derived,
        Some(DerivedDay::Missed)
    );
}

#[tokio::test(start_paused = true)]
async fn the_flip_happens_at_the_start_even_when_it_is_off_any_polling_grid() {
    // 9:55:30 is not a multiple of any period the source might poll at.
    let mut env = Env::start(
        true,
        Arc::new(TokioClock::new(pinned_start())),
        Arc::new(FakeFacts(instance("2026-12-02T15:55:30Z", false, false))),
        None,
        |_| {},
    );
    let _ = env.next_state().await;
    tokio::time::advance(Duration::from_secs(5 * 60 + 29)).await; // 9:55:29
    let_source_run().await;
    assert!(env
        .drain_states()
        .iter()
        .all(|s| s.today_state.derived == Some(DerivedDay::Upcoming)));
    tokio::time::advance(Duration::from_secs(2)).await; // 9:55:31
    let_source_run().await;
    let after = env.drain_states();
    assert!(
        after
            .iter()
            .any(|s| s.today_state.derived == Some(DerivedDay::Missed)),
        "{after:?}"
    );
}

// ── SD-9: reading a huge file ─────────────────────────────────────────────────

#[test]
fn a_read_never_returns_more_than_512_kib_plus_one_byte() {
    let tmp = TempDir::new().unwrap();
    let big = tmp.path().join("2026-12-02.json");
    std::fs::write(&big, vec![b' '; MAX_FILE_BYTES * 3]).unwrap();
    let reader = Reader::default();
    let bytes = reader.read(&big).expect("a regular file is read");
    assert_eq!(bytes.len(), MAX_FILE_BYTES + 1);
    assert_eq!(reader.count(), 1);

    // A file at the limit is returned whole, and a small one as it is.
    let exact = tmp.path().join("exact.json");
    std::fs::write(&exact, vec![b' '; MAX_FILE_BYTES]).unwrap();
    assert_eq!(reader.read(&exact).unwrap().len(), MAX_FILE_BYTES);
    let small = tmp.path().join("small.json");
    std::fs::write(&small, b"{}").unwrap();
    assert_eq!(reader.read(&small).unwrap(), b"{}");
}

#[test]
fn the_reader_refuses_links_folders_and_pipes_without_opening_them() {
    let tmp = TempDir::new().unwrap();
    let reader = Reader::default();
    let target = tmp.path().join("target.json");
    std::fs::write(&target, b"{}").unwrap();
    let link = tmp.path().join("link.json");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(reader.read(&link).is_err());
    assert!(reader.read(tmp.path()).is_err());
    let fifo = tmp.path().join("pipe.json");
    mkfifo(&fifo);
    assert!(reader.read(&fifo).is_err());
    assert!(reader.read(&tmp.path().join("missing.json")).is_err());
    assert_eq!(reader.count(), 0, "nothing was opened");
}

#[tokio::test]
async fn a_100_mib_file_is_too_large_and_is_rejected_quickly() {
    let started = Instant::now();
    let mut env = Env::pinned(|dir| {
        let f = std::fs::File::create(dir.join("2026-12-02.json")).unwrap();
        f.set_len(100 * 1024 * 1024).unwrap(); // sparse: reading it all would be slow and large
    });
    let state = env.next_state().await;
    assert_eq!(state.today_state.kind, TodayKind::Unreadable);
    let today = state.days.iter().find(|d| d.date == "2026-12-02").unwrap();
    assert_eq!(today.outcome, StandupOutcome::TooLarge);
    let day = env.handle.day("2026-12-02").await.unwrap();
    assert_eq!(day.outcome, StandupOutcome::TooLarge);
    assert!(day.report.is_none());
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "took {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_file_one_byte_over_512_kib_is_too_large_in_the_folder_too() {
    let mut env = Env::pinned(|dir| {
        let mut v = fixture_json("f19-replace-a.json");
        v["pad"] = json!("");
        let empty = serde_json::to_vec(&v).unwrap().len();
        v["pad"] = json!("p".repeat(MAX_FILE_BYTES + 1 - empty));
        let bytes = serde_json::to_vec(&v).unwrap();
        assert_eq!(bytes.len(), MAX_FILE_BYTES + 1);
        put(dir, "2026-12-02.json", &bytes);
    });
    let state = env.next_state().await;
    assert_eq!(state.today_state.kind, TodayKind::Unreadable);
    assert_eq!(
        env.handle.day("2026-12-02").await.unwrap().outcome,
        StandupOutcome::TooLarge
    );
}

#[tokio::test]
async fn the_largest_allowed_report_fits_in_one_frame() {
    let mut env = Env::pinned(|dir| put_fixture(dir, "f10-at-limits.json", "2026-12-02.json"));
    let state = env.next_state().await;
    assert_eq!(state.today_state.kind, TodayKind::Ok);
    assert_eq!(state.today_state.count, Some(200));
    let frame = serde_json::to_string(&ServerMsg::StandupState { state }).unwrap();
    assert!(
        frame.len() < MAX_FRAME_LEN,
        "the state frame is {} bytes, the limit {MAX_FRAME_LEN}",
        frame.len()
    );
    let day = env.handle.day("2026-12-02").await.unwrap();
    let reply = serde_json::to_string(&ServerMsg::StandupDay {
        request_id: "r".into(),
        result: WorkResult::Ok(day),
    })
    .unwrap();
    assert!(reply.len() < MAX_FRAME_LEN, "{}", reply.len());
}

// ── day requests ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_day_request_reads_the_file_fresh_and_unknown_dates_are_unknown_item() {
    let env = Env::pinned(|dir| put_fixture(dir, "f19-replace-a.json", "2026-12-02.json"));
    let a = env.handle.day("2026-12-02").await.unwrap();
    // Rewritten between state publications: the request still sees the new bytes.
    put_fixture(&env.dir, "f19-replace-b.json", "2026-12-02.json");
    let b = env.handle.day("2026-12-02").await.unwrap();
    assert_ne!(a.digest, b.digest);
    assert_eq!(item_count(&b), Some(4));

    for bad in [
        "2026-12-09",
        "not-a-date",
        "",
        "2026-13-01",
        "../etc/passwd",
        "2026-12-2",
    ] {
        let err = env.handle.day(bad).await.expect_err(bad);
        assert_eq!(err.code, "unknown_item", "{bad:?}");
    }
}

#[tokio::test]
async fn a_day_request_matches_what_the_pure_parser_makes_of_the_same_bytes() {
    let env = Env::pinned(|dir| put_fixture(dir, "f13-plain-text.json", "2026-12-02.json"));
    let day = env.handle.day("2026-12-02").await.unwrap();
    let want = parse(
        date("2026-12-02"),
        &fixture_bytes("f13-plain-text.json"),
        &ParseCtx {
            jira_host: Some(JIRA.into()),
            has_md: false,
            md_path: None,
        },
    );
    assert_eq!(day, want);
}

// ── SD-18: nothing from a report reaches a log ────────────────────────────────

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

fn assert_no_report_text_in_logs() {
    let logs = captured_logs().to_lowercase();
    assert!(
        !logs.contains("sumark"),
        "a report's text reached a log:\n{}",
        captured_logs()
            .lines()
            .filter(|l| l.to_lowercase().contains("sumark"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// Install `file` as `name` and wait for the source to have read it.
async fn install_and_read(env: &mut Env, file: &str, as_name: &str) {
    put_fixture(&env.dir, file, as_name);
    env.handle.refresh();
    let want = parse(
        date(as_name.trim_end_matches(".json")),
        &fixture_bytes(file),
        &ParseCtx {
            jira_host: Some(JIRA.into()),
            has_md: false,
            md_path: None,
        },
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        // The digest too: a rewrite with the same outcome is a new state.
        let state = env.handle.state();
        let seen = state
            .days
            .iter()
            .any(|d| d.date == want.date && d.outcome == want.outcome)
            && state
                .latest
                .as_ref()
                .is_none_or(|l| l.date != want.date || l.digest == want.digest);
        if seen {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // A day request is a second read of the same file.
    let _ = env.handle.day(&want.date).await;
}

#[tokio::test]
async fn the_log_marker_reports_install_rewrite_and_request_without_logging_any_of_their_text() {
    install_log_capture();
    let mut env = Env::pinned(|_| {});
    let _ = env.next_state().await;

    for (file, name) in [
        ("f20-log-marker.json", "2026-12-02.json"),
        ("f20-log-marker-malformed.json", "2026-12-02.json"),
        ("f20-log-marker.json", "2026-12-02.json"),
        ("f19-replace-a.json", "2026-12-02.json"),
        ("f20-log-marker.json", "2026-12-02.json"),
    ] {
        install_and_read(&mut env, file, name).await;
    }
    // Both frames the Mac gets carry the marker (so the check has teeth) ...
    let day = env.handle.day("2026-12-02").await.unwrap();
    assert!(serde_json::to_string(&day).unwrap().contains("SUMARK-6612"));
    assert!(serde_json::to_string(&env.handle.state())
        .unwrap()
        .contains("SUMARK-6612"));
    // ... and none of it is in the logs.
    assert_no_report_text_in_logs();
}

#[tokio::test]
async fn no_fixture_logs_any_text_and_the_capture_does_see_the_standup_lines() {
    install_log_capture();
    let mut env = Env::pinned(|_| {});
    let _ = env.next_state().await;
    for e in manifest() {
        let file = e["file"].as_str().unwrap();
        let name = e["install_as"].as_str().unwrap();
        install_and_read(&mut env, file, name).await;
        std::fs::remove_file(env.dir.join(name)).unwrap();
    }
    assert_no_report_text_in_logs();

    // Positive control: the capture works and the standup lines carry the
    // date, the outcome and the malformed code, and nothing else of a report.
    let logs = captured_logs();
    let standup: Vec<&str> = logs.lines().filter(|l| l.contains("standup")).collect();
    assert!(!standup.is_empty(), "no standup log lines were captured");
    assert!(
        standup.iter().any(|l| l.contains("2026-12-02")),
        "{standup:?}"
    );
    assert!(
        standup
            .iter()
            .any(|l| l.contains("Malformed") && l.contains("DuplicateId")),
        "the malformed code is logged: {standup:?}"
    );
    for line in &standup {
        for text in [
            "Synthetic",
            "Facility A",
            "RM-1221",
            "Reviewed 14 PRs",
            "Carefeed",
            "reconciliation",
        ] {
            assert!(!line.contains(text), "{text:?} in log line {line:?}");
        }
    }
}

#[tokio::test]
async fn a_rejected_day_logs_no_text_either() {
    install_log_capture();
    let mut env = Env::pinned(|dir| {
        // Not JSON at all, with the marker in it.
        put(dir, "2026-12-02.json", b"SUMARK-6612 { not json");
        put(dir, "2026-12-01.json", b"{\"headline\": \"sumark6612\"");
    });
    let _ = env.next_state().await;
    let _ = env.handle.day("2026-12-02").await;
    let _ = env.handle.day("2026-12-01").await;
    assert_no_report_text_in_logs();
}

#[test]
fn the_pinned_dates_used_here_are_what_they_claim() {
    // A guard on the helpers themselves: 15:50Z on 12-02 is 9:50 am Central.
    let t = Utc.with_ymd_and_hms(2026, 12, 2, 15, 50, 0).unwrap();
    assert_eq!(pinned_start(), t);
    assert_eq!(
        utc("2026-12-03T04:30:00Z").to_rfc3339(),
        "2026-12-03T04:30:00+00:00"
    );
}

// ── dotfiles ──────────────────────────────────────────────────────────────────

#[test]
fn a_dotfile_named_like_a_report_is_not_a_report() {
    use nostromo::data::standup::folder::{list, parse_name};
    for name in [
        ".2026-12-05.json",
        ".2026-12-05.md",
        ".2026-12-05.json.tmp",
        ".2026-12-05.claim",
        "2026-12-05.json.tmp",
        "2026-12-5.json",
        "2026-13-45.json",
        " 2026-12-05.json",
    ] {
        assert!(
            parse_name(name).is_none(),
            "{name} must not be a report name"
        );
    }
    assert!(parse_name("2026-12-05.json").is_some());
    assert!(parse_name("2026-12-05.md").is_some());

    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join(".2026-12-05.json"), b"{}").unwrap();
    std::fs::write(tmp.path().join(".2026-12-06.md"), b"# x").unwrap();
    std::fs::write(tmp.path().join("2026-12-07.json"), b"{}").unwrap();
    let days = list(tmp.path()).unwrap();
    assert_eq!(days.len(), 1, "only the real name is listed: {days:?}");
}

// ── the debounce really debounces ─────────────────────────────────────────────

#[tokio::test]
async fn a_burst_of_rewrites_is_one_read_and_one_publication_after_the_debounce() {
    let mut env = Env::start(
        true,
        Arc::new(Pinned(pinned_start())),
        Arc::new(UnknownDayFacts),
        Some(Duration::from_millis(300)),
        |_| {},
    );
    assert_eq!(env.next_state().await.folder, FolderState::Ready);
    env.drain_states();

    for i in 0..5 {
        let mut v = fixture_json("f19-replace-b.json");
        v["sections"][0]["sections"][0]["items"][0]["headline"] = json!(format!("burst {i}"));
        put(
            &env.dir,
            "2026-12-02.json",
            &serde_json::to_vec(&v).unwrap(),
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        env.drain_states().is_empty(),
        "nothing is read or published while the burst is inside the debounce window"
    );
    let reads_during_burst = env.handle.files_read();

    let settled = env
        .next_state_where("the burst's last write", |s| {
            s.today_state.kind == TodayKind::Ok
        })
        .await;
    assert_eq!(
        latest_headline(&settled, "k-1").as_deref(),
        Some("burst 4"),
        "the one publication carries the last write"
    );
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert!(env.drain_states().is_empty(), "exactly one publication");
    assert_eq!(
        env.handle.files_read() - reads_during_burst,
        1,
        "the burst cost one read of the file"
    );
}

// ── errors and odd days ───────────────────────────────────────────────────────

#[test]
fn a_read_error_is_not_cached_and_the_file_is_tried_again() {
    use nostromo::data::standup::contract::ParseCtx;
    use nostromo::data::standup::folder::{list, ParseCache, Reader};
    let tmp = TempDir::new().unwrap();
    let d = date("2026-12-02");
    let path = tmp.path().join("2026-12-02.json");
    let bytes = ok_report("2026-12-02");
    std::fs::write(&path, &bytes).unwrap();
    let key = list(tmp.path())
        .unwrap()
        .remove(&d)
        .and_then(|f| f.json)
        .expect("listed");
    let reader = Reader::default();
    let ctx = ParseCtx::default();
    let mut cache = ParseCache::default();

    // The read fails (the file is gone), the fingerprint is the same.
    std::fs::remove_file(&path).unwrap();
    let first = cache.day(&reader, tmp.path(), d, &key, &ctx);
    assert_eq!(first.summary.outcome, StandupOutcome::Malformed);
    assert_eq!(
        first.day.malformed_code,
        Some(nostromo::data::standup::wire::MalformedCode::Unreadable)
    );

    // Readable again under the very same fingerprint: the failure was not kept.
    std::fs::write(&path, &bytes).unwrap();
    let second = cache.day(&reader, tmp.path(), d, &key, &ctx);
    assert_eq!(second.summary.outcome, StandupOutcome::Ok);
}

#[tokio::test]
async fn an_unreadable_file_becomes_readable_on_the_next_build_after_chmod() {
    use std::os::unix::fs::PermissionsExt;
    // Root reads through mode 0; the cache-level test above covers that case.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("running as root: permissions cannot make a file unreadable");
        return;
    }
    let mut env = Env::pinned(|dir| {
        put(dir, "2026-12-02.json", &ok_report("2026-12-02"));
        std::fs::set_permissions(
            dir.join("2026-12-02.json"),
            std::fs::Permissions::from_mode(0o000),
        )
        .unwrap();
    });
    let path = env.dir.join("2026-12-02.json");
    let state = env.next_state().await;
    assert_eq!(state.today_state.kind, TodayKind::Unreadable);
    // chmod changes only ctime: size, mtime and inode are as they were.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    env.handle.refresh();
    let state = env
        .next_state_where("readable", |s| s.today_state.kind == TodayKind::Ok)
        .await;
    assert_eq!(state.days[0].outcome, StandupOutcome::Ok);
}

#[test]
fn a_file_that_cannot_be_read_is_an_unreadable_day() {
    use nostromo::data::standup::contract::ParseCtx;
    use nostromo::data::standup::folder::{read_day, Reader};
    let tmp = TempDir::new().unwrap();
    let day = read_day(
        &Reader::default(),
        tmp.path(),
        date("2026-12-05"),
        &ParseCtx::default(),
    );
    assert_eq!(day.outcome, StandupOutcome::Malformed);
    assert_eq!(
        serde_json::to_value(&day).unwrap()["malformed_code"],
        "unreadable"
    );
    assert!(day.report.is_none());
}

#[tokio::test]
async fn a_folder_that_cannot_be_inspected_is_an_io_error_not_a_crash() {
    isolate_home();
    let tmp = TempDir::new().unwrap();
    // A name longer than a file system allows: `lstat` fails with something
    // other than "not found".
    let dir = tmp.path().join("a".repeat(300));
    let (tx, mut rx) = broadcast::channel(16);
    let _handle = spawn(StandupDeps {
        dir,
        broadcast_tx: tx,
        republish_rx: None,
        jira_site: jira_site(tmp.path()),
        facts: Arc::new(UnknownDayFacts),
        clock: Arc::new(Pinned(pinned_start())),
        debounce: Some(Duration::from_millis(40)),
    });
    let state = loop {
        match tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("a state")
        {
            Ok(ServerMsg::StandupState { state }) => break state,
            _ => continue,
        }
    };
    assert_eq!(state.folder, FolderState::Error);
    assert_eq!(
        state.error_class,
        Some(nostromo::data::standup::wire::ErrorClass::Io)
    );
}

struct PanickingFacts;

impl StandupDayFacts for PanickingFacts {
    fn for_date(&self, _date: NaiveDate) -> DayFacts {
        panic!("a provider that crashes");
    }
    fn changed(&self) -> Option<watch::Receiver<()>> {
        None
    }
}

#[tokio::test]
async fn a_crashed_source_says_so_instead_of_going_quiet() {
    isolate_home();
    let tmp = TempDir::new().unwrap();
    let (tx, mut rx) = broadcast::channel(16);
    let handle = spawn(StandupDeps {
        dir: tmp.path().join("standup-reports"),
        broadcast_tx: tx,
        republish_rx: None,
        jira_site: jira_site(tmp.path()),
        facts: Arc::new(PanickingFacts),
        clock: Arc::new(Pinned(pinned_start())),
        debounce: None,
    });
    let state = loop {
        match tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("a state")
        {
            Ok(ServerMsg::StandupState { state }) => break state,
            _ => continue,
        }
    };
    assert_eq!(state.folder, FolderState::Error);
    assert_eq!(
        state.error_class,
        Some(nostromo::data::standup::wire::ErrorClass::Internal)
    );
    assert_eq!(handle.state().folder, FolderState::Error);
}

#[tokio::test]
async fn a_report_dated_tomorrow_is_listed_but_never_the_latest() {
    let mut env = Env::pinned(|dir| {
        put(dir, "2026-12-01.json", &ok_report("2026-12-01"));
        put(dir, "2026-12-03.json", &ok_report("2026-12-03"));
    });
    let state = env.next_state().await;
    assert!(day_dates(&state).contains(&"2026-12-03".to_string()));
    assert_eq!(state.last_good.as_deref(), Some("2026-12-01"));
    assert_eq!(state.latest.as_ref().unwrap().date, "2026-12-01");
    assert_eq!(state.today_state.kind, TodayKind::None);
}

#[tokio::test]
async fn files_dated_after_tomorrow_take_no_slot_and_are_counted_in_one_log_fact() {
    let mut env = Env::pinned(|dir| {
        // 365 real days ending today, and 30 days of a wrong clock after tomorrow.
        for back in 0..365 {
            let d = date("2026-12-02") - chrono::Duration::days(back);
            put(dir, &format!("{d}.json"), &skipped_report(&d.to_string()));
        }
        for ahead in 2..32 {
            let d = date("2026-12-02") + chrono::Duration::days(ahead);
            put(dir, &format!("{d}.json"), &ok_report(&d.to_string()));
        }
        put(dir, "2026-12-03.json", &ok_report("2026-12-03"));
        put(dir, "2026-12-04.md", b"# a wrong clock");
    });
    let state = env.next_state().await;
    let dates = day_dates(&state);
    assert_eq!(dates.len(), 365);
    assert_eq!(dates[0], "2026-12-03", "tomorrow is the newest listed");
    assert_eq!(dates[1], "2026-12-02");
    assert!(
        dates.contains(&"2026-12-02".to_string())
            && dates.iter().all(|d| d.as_str() <= "2026-12-03"),
        "{dates:?}"
    );
    assert_eq!(
        dates.last().unwrap(),
        "2025-12-04",
        "the oldest real days are not pushed out beyond the one tomorrow takes"
    );
    assert_eq!(state.last_good, None, "no ok day dated today or before");
    assert_eq!(state.latest.as_ref().unwrap().date, "2026-12-02");
    let logs = captured_logs();
    let facts = logs
        .lines()
        .filter(|l| l.contains("future-dated files ignored"))
        .collect::<Vec<_>>();
    assert!(!facts.is_empty(), "no log fact for the ignored files");
    assert!(facts.iter().all(|l| l.contains("count=30")), "{facts:?}");
    assert!(
        facts
            .iter()
            .all(|l| !l.contains("2026-") && !l.contains("2027-")),
        "no name beyond a count: {facts:?}"
    );
}

#[tokio::test]
async fn a_burst_of_day_requests_is_all_answered() {
    let env = Env::pinned(|dir| {
        for i in 0..30 {
            let d = date("2026-11-01") + chrono::Duration::days(i);
            put(dir, &format!("{d}.json"), &ok_report(&d.to_string()));
        }
    });
    let mut tasks = Vec::new();
    for i in 0..120 {
        let handle = env.handle.clone();
        let d = date("2026-11-01") + chrono::Duration::days(i % 30);
        tasks.push(tokio::spawn(async move {
            (d.to_string(), handle.day(&d.to_string()).await)
        }));
    }
    for t in tasks {
        let (d, answer) = t.await.unwrap();
        assert_eq!(answer.expect("answered").date, d);
    }
}

#[tokio::test]
async fn only_the_newest_365_days_are_read() {
    let mut env = Env::pinned(|dir| {
        let start = date("2025-01-01");
        for i in 0..400 {
            let d = start + chrono::Duration::days(i);
            put(dir, &format!("{d}.json"), &ok_report(&d.to_string()));
        }
    });
    let state = env.next_state().await;
    assert_eq!(state.days.len(), 365);
    assert_eq!(
        env.handle.files_read(),
        365,
        "older files are not even opened"
    );
}
